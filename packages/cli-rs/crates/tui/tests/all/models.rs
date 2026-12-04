//! Model selection and usage dialogs against recorded cells and server responses.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_api::client::Client;
use opencode_api::transport::{BoxFuture, Request, Response, Transport};
use opencode_local::cli_config::Info;
use opencode_local::model_pref::Model;
use opencode_local::storage::Storage;
use opencode_parity::fixtures_dir;
use opencode_store::{Data, Options as StoreOptions};
use opencode_tui::dialogs::go_upsell::{self, Offer};
use opencode_tui::dialogs::model;
use opencode_tui::dialogs::{agent, speed, usage, usage_model, variant};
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

#[test]
fn model_dialog_matches_typescript_opened_and_filtered() {
    let kit = kit(90, 60);
    model::show(&kit.local, None);
    kit.wait_for("favorite");
    support::wait_fixture(&kit.app, "E.16/model");
    kit.app.type_text("gpt");
    kit.wait_for("GPT-5 mini");
    support::wait_fixture(&kit.app, "E.16/model-filter");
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
fn speed_dialog_matches_typescript() {
    let kit = kit(90, 34);
    speed::show(&kit.local);
    kit.wait_for("Standard");
    support::wait_fixture(&kit.app, "E.16/speed");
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
    for text in ["usage ctrl+u", "per 1M", "left"] {
        assert!(!screen.contains(text), "{text:?} showed:\n{screen}");
    }
    kit.app.press("ctrl+u");
    kit.app.wait_until(Duration::from_millis(100), || false);
    assert!(kit.app.text().contains("Search models"), "ctrl+u left the picker:\n{}", kit.app.text());
}

#[test]
fn a_search_with_spaces_ranks_by_its_words_across_title_and_provider() {
    let h = mount();
    h.app.press("ctrl+x");
    h.app.press("m");
    h.wait_for("Search models");
    // fuzzysort's default score sums each word's best key: "Grok Code" (OpenCode) before "Claude Haiku".
    h.app.type_text("o c");
    let screen = h.wait_for("Grok Code");
    let at = |name: &str| screen.find(name).unwrap_or_else(|| panic!("no {name}:\n{screen}"));
    assert!(at("Grok Code") < at("Claude Haiku"), "{screen}");
    assert!(at("Claude Haiku") < at("Claude Sonnet"), "{screen}");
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
fn a_speed_switches_the_model_and_shows_beside_its_name() {
    let h = mount();
    let local = h.tui.local.clone();
    let sonnet = |id: &str| Some(Model::new("anthropic", id));
    assert_eq!(local.speed(), None);
    let slash = h.tui.keymap.commands().into_iter().find(|command| command.id == "speed.list").and_then(|c| c.slash);
    assert_eq!(slash.map(|slash| (slash.name, slash.aliases)), Some(("speed".to_owned(), vec!["fast".to_owned()])));

    h.tui.keymap.dispatch("speed.list", None);
    h.wait_for("Select speed");
    h.app.press("down");
    h.app.press("return");
    // The speed is a model of its own; the name shown stays the model's, with its variant.
    assert_eq!(local.current(), sonnet("claude-sonnet-fast"));
    assert_eq!(local.speed().as_deref(), Some("fast"));
    assert_eq!(local.standard(), sonnet("claude-sonnet"));
    assert_eq!(local.variant().as_deref(), Some("high"));
    h.wait_for("Claude Sonnet Anthropic · high · fast");
    h.wait_file(|file| file["speed"]["anthropic/claude-sonnet"] == "fast");

    // Slowest, standard, fastest, around.
    h.tui.keymap.dispatch("speed.cycle", None);
    assert_eq!(local.current(), sonnet("claude-sonnet-flex"));
    h.tui.keymap.dispatch("speed.cycle", None);
    assert_eq!(local.current(), sonnet("claude-sonnet"));
    h.wait_file(|file| file["speed"].as_object().is_some_and(|speed| speed.is_empty()));

    // A model without speeds has no speed commands.
    local.set(&Model::new("openai", "gpt-5"), false);
    assert!(h.tui.keymap.commands().iter().all(|command| !command.id.starts_with("speed.")));
    assert_no_writes(&h.fixture);
}

#[test]
fn a_model_runs_at_its_last_speed_and_lists_name_it_once() {
    let home = opencode_util::temp::tempdir().unwrap();
    let paths = support::home_paths(home.path());
    std::fs::create_dir_all(&paths.state).unwrap();
    let fast = model_ref("anthropic", "claude-sonnet-fast");
    let preferences = json!({
        "recent": [model_ref("anthropic", "claude-sonnet-flex"), model_ref("anthropic", "claude-sonnet")],
        "favorite": [fast, model_ref("anthropic", "claude-sonnet")],
        "variant": {},
        "speed": { "anthropic/claude-sonnet": "fast", "openai/gpt-5": "fast" },
    });
    std::fs::write(paths.state.join("model.json"), preferences.to_string()).unwrap();
    let deps = Deps { roots: support::roots(paths, "test"), route: Route::Home, ..support::deps(Server::new()) };
    let h = support::mount(100, 34, deps);
    let local = h.tui.local.clone();
    assert!(h.app.wait_until(WAIT, || local.ready() && local.catalog_ready() && !local.agents().is_empty()));
    assert_eq!(local.current(), Some(Model::new("anthropic", "claude-sonnet-fast")));
    assert_eq!(local.recent(), [Model::new("anthropic", "claude-sonnet")]);
    assert_eq!(local.favorite(), [Model::new("anthropic", "claude-sonnet")]);
    // A speed the model does not have is its standard speed.
    local.set(&Model::new("openai", "gpt-5"), false);
    assert_eq!(local.current(), Some(Model::new("openai", "gpt-5")));
    // Removing the favorite removes the entry saved at another speed too.
    local.toggle_favorite(&Model::new("anthropic", "claude-sonnet"));
    assert!(local.favorite().is_empty());
}

#[test]
fn a_speed_switch_uses_the_targets_legacy_variant_instead_of_its_siblings() {
    let home = opencode_util::temp::tempdir().unwrap();
    let paths = support::home_paths(home.path());
    std::fs::create_dir_all(&paths.state).unwrap();
    // Saved before speeds shared their model's variant.
    let preferences = json!({
        "recent": [],
        "favorite": [],
        "variant": { "anthropic/claude-sonnet-flex": "low", "anthropic/claude-sonnet-fast": "high" },
        "speed": {},
    });
    std::fs::write(paths.state.join("model.json"), preferences.to_string()).unwrap();
    let deps = Deps { roots: support::roots(paths, "test"), route: Route::Home, ..support::deps(Server::new()) };
    let h = support::mount(100, 34, deps);
    let local = h.tui.local.clone();
    assert!(h.app.wait_until(WAIT, || local.ready() && local.catalog_ready() && !local.agents().is_empty()));
    assert_eq!(local.current(), Some(Model::new("anthropic", "claude-sonnet")));
    assert_eq!(local.variant().as_deref(), Some("low"));
    local.set_speed(Some("fast"));
    assert_eq!(local.current(), Some(Model::new("anthropic", "claude-sonnet-fast")));
    assert_eq!(local.variant().as_deref(), Some("high"));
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
            "speed": {},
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

#[test]
fn every_model_is_found_by_its_id_and_by_provider_and_id() {
    let (providers, models) = corpus_catalog();
    let (h, _home) = serve(providers, models.clone(), support::decode(PICKER));
    for info in models.as_array().unwrap() {
        let (provider, id) = (info["providerID"].as_str().unwrap(), info["id"].as_str().unwrap());
        for query in [id.to_owned(), format!("{provider}/{id}")] {
            let found = model::options(&h.tui.local, &query);
            assert!(found.iter().any(|option| option.value == Model::new(provider, id)), "{query}");
        }
    }
}
#[test]
fn a_title_lists_its_model_from_the_first_provider_first() {
    let (providers, models) = corpus_catalog();
    let (h, _home) = serve(providers.clone(), models.clone(), support::decode(PICKER));
    let rank = |info: &Value| providers.as_array().unwrap().iter().position(|p| p["id"] == info["providerID"]);
    let models = models.as_array().unwrap();
    for info in models {
        let title = info["name"].as_str().unwrap();
        let first = models.iter().filter(|other| other["name"] == title).min_by_key(|other| rank(other)).unwrap();
        let found = model::options(&h.tui.local, title);
        let first = Model::new(first["providerID"].as_str().unwrap(), first["id"].as_str().unwrap());
        assert_eq!(found.first().map(|option| &option.value), Some(&first), "{title}");
    }
}
#[test]
fn rows_show_the_whole_provider_where_no_header_names_it_and_the_detail_line_the_facts() {
    let (providers, models) = corpus_catalog();
    let (h, _home) = serve(providers.clone(), models.clone(), support::decode(PICKER));
    let local = h.tui.local.clone();
    local.toggle_favorite(&Model::new("opencode", "big-pickle"));
    local.set(&Model::new("digitalocean", "openai-o1"), true);
    let name =
        |id: &str| providers.as_array().unwrap().iter().find(|p| p["id"] == id).unwrap()["name"].as_str().unwrap();
    let models = models.as_array().unwrap();
    let searched = models.iter().flat_map(|info| model::options(&local, info["name"].as_str().unwrap()));
    for row in model::options(&local, "").into_iter().chain(searched) {
        let provider = name(&row.value.provider_id);
        let shown: Vec<&str> = row.columns.iter().map(|column| column.text.as_str()).collect();
        let want: &[&str] = if row.category.as_deref() == Some(provider) { &[] } else { &[provider] };
        assert_eq!(shown, want, "{:?} under {:?}", row.value, row.category);
    }
    let listed = model::options(&local, "");
    for info in models {
        let value = Model::new(info["providerID"].as_str().unwrap(), info["id"].as_str().unwrap());
        let date = opencode_util::time::Date::from_days(info["time"]["released"].as_i64().unwrap() / 86_400_000);
        let month = format!("{} {}", opencode_util::time::MONTHS[date.month as usize - 1], date.year);
        // The catalog's models have a 1K context, no price unless free, and no status tag.
        let free = (value.provider_id == "opencode").then_some("Free");
        let facts = ["1K context"].into_iter().chain(free).chain([month.as_str()]).collect::<Vec<_>>().join(" · ");
        let row = listed.iter().find(|row| row.value == value).unwrap();
        assert!(matches!(&row.detail, Some(select::Detail::Text(text)) if *text == facts), "{value:?}");
    }
    // The column fits the longest provider name whole.
    model::show(&local, None);
    assert!(h.wait_for("Favorites").contains("Anomaly / OpenCode "));
}
#[test]
fn every_model_stays_in_its_provider_group_and_the_current_one_is_marked_once() {
    let (providers, models) = corpus_catalog();
    let all: Vec<Model> = models
        .as_array()
        .unwrap()
        .iter()
        .map(|m| Model::new(m["providerID"].as_str().unwrap(), m["id"].as_str().unwrap()))
        .collect();
    let (h, _home) = serve(providers, models, support::decode(PICKER));
    h.app.resize(100, 200);
    let local = h.tui.local.clone();
    let mut rng = support::model::Rng::new(1);
    for _ in 0..12 {
        let model = rng.pick(&all);
        if rng.below(2) == 0 {
            local.set(model, true);
        } else {
            local.toggle_favorite(model);
        }
        let listed = model::options(&local, "");
        let grouped = |model: &Model| {
            listed
                .iter()
                .any(|row| row.value == *model && !matches!(row.category.as_deref(), Some("Favorites" | "Recent")))
        };
        for model in &all {
            assert!(grouped(model), "{model:?} left its group");
        }
        model::show(&local, None);
        assert_eq!(h.wait_for("Search models").matches('▪').count(), 1);
        h.tui.dialogs.clear();
    }
}
#[test]
fn a_title_word_and_a_variant_select_the_model_with_that_variant() {
    let (providers, models) = corpus_catalog();
    let (h, _home) = serve(providers, models.clone(), support::decode(PICKER));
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
                // The model's rows show the variant it now runs with.
                let titles =
                    model::options(&local, "").into_iter().filter(|row| row.value == model).map(|row| row.title);
                assert!(titles.collect::<Vec<_>>().iter().all(|title| title.ends_with(&format!(" · {variant}"))));
            }
        }
    }
}
/// The config that turns both picker experiments on.
const COLLAPSE: &str = r#"{ "experimental": { "model-picker": true, "model-picker-collapse": true } }"#;

#[test]
fn older_versions_collapse_but_never_the_current_favorite_or_recent_models() {
    let (providers, models) = corpus_catalog();
    let all: Vec<Model> = models
        .as_array()
        .unwrap()
        .iter()
        .map(|m| Model::new(m["providerID"].as_str().unwrap(), m["id"].as_str().unwrap()))
        .collect();
    let (h, _home) = serve(providers, models, support::decode(COLLAPSE));
    let local = h.tui.local.clone();
    // The models in their groups, and how many each group's `N older` row holds.
    let grouped = || {
        let rows = model::options(&local, "");
        let rows = rows.into_iter().filter(|row| !matches!(row.category.as_deref(), Some("Favorites" | "Recent")));
        let (older, shown): (Vec<_>, Vec<_>) = rows.partition(|row| row.value.model_id.is_empty());
        let older: usize = older.iter().map(|row| row.title.split(' ').next().unwrap().parse::<usize>().unwrap()).sum();
        (shown.into_iter().map(|row| row.value).collect::<Vec<_>>(), older)
    };
    assert!(grouped().1 > 0);
    let mut rng = support::model::Rng::new(2);
    for _ in 0..12 {
        let model = rng.pick(&all);
        if rng.below(2) == 0 {
            local.set(model, true);
        } else {
            local.toggle_favorite(model);
        }
        let (shown, older) = grouped();
        assert_eq!(shown.len() + older, all.len());
        for model in local.recent().into_iter().chain(local.favorite()).chain(local.current()) {
            assert!(shown.contains(&model), "{model:?} collapsed");
        }
    }
    // Enter on an `N older` row lists the group's older versions in place of it.
    h.app.resize(100, 200);
    let listed = model::options(&local, "");
    let from = listed.iter().position(|row| Some(&row.value) == local.standard().as_ref()).unwrap();
    let to = listed.iter().position(|row| row.value.model_id.is_empty()).unwrap();
    model::show(&local, None);
    let rows = h.wait_for("older").matches(" older").count();
    (0..from.abs_diff(to)).for_each(|_| h.app.press(if to > from { "down" } else { "up" }));
    h.app.press("return");
    h.wait("the group to expand", || h.app.text().matches(" older").count() == rows - 1);
}
/// The corpus catalog, cut from models.dev (`packages/core/src/models-dev/snapshot.txt`) with its release dates: the
/// providers, in the picker's provider order, and the models in server order (newest first).
fn corpus_catalog() -> (Value, Value) {
    const PROVIDERS: &[(&str, &str)] = &[
        ("opencode", "Anomaly / OpenCode"),
        ("openai", "OpenAI"),
        ("anthropic", "Anthropic"),
        ("github-copilot", "GitHub Copilot"),
        ("openrouter", "OpenRouter"),
        ("digitalocean", "DigitalOcean"),
    ];
    const MODELS: &[(&str, &str, &str, &str)] = &[
        ("opencode", "seaglass-alpha-free", "Seaglass Alpha Free", "2026-11-26"),
        ("opencode", "tidepool-alpha-free", "Tidepool Alpha Free", "2026-11-18"),
        ("opencode", "hy4-flash-free", "Hy4 flash Free", "2026-11-16"),
        ("opencode", "iceman-free", "Iceman Free", "2026-11-06"),
        ("opencode", "flint-40b-free", "Flint 40B Free", "2026-10-21"),
        ("opencode", "nemotron-3.5-super-vl-free", "Nemotron 3.5 Super VL Free", "2026-10-15"),
        ("opencode", "beam-free", "Beam Free", "2026-10-05"),
        ("opencode", "mimo-v2.6-flash-free", "MiMo-V2.6-Flash Free", "2026-09-22"),
        ("opencode", "nemotron-3.5-lightning-free", "Nemotron 3.5 Lightning Free", "2026-08-11"),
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
        ("digitalocean", "openai-o3", "OpenAI o3", "2025-04-16"),
        ("digitalocean", "openai-gpt-4.1", "OpenAI GPT-4.1", "2025-04-14"),
        ("digitalocean", "openai-o1", "OpenAI o1", "2024-12-05"),
        ("digitalocean", "openai-gpt-4o", "OpenAI GPT-4o", "2024-05-13"),
    ];
    // models.dev's families of the models that have an older version in the catalog.
    const FAMILIES: &[(&str, &str)] = &[
        ("gpt-6.2-sol", "gpt-sol"),
        ("gpt-6.1-sol", "gpt-sol"),
        ("gpt-6-sol", "gpt-sol"),
        ("gpt-6.2-astra", "gpt-astra"),
        ("gpt-6-astra", "gpt-astra"),
        ("gpt-6-luna", "gpt-luna"),
        ("gpt-5.6-luna", "gpt-luna"),
        ("openai-gpt-5", "gpt"),
        ("openai-gpt-4.1", "gpt"),
        ("openai-gpt-4o", "gpt"),
        ("openai-o3", "o"),
        ("openai-o1", "o"),
    ];
    let mut models = MODELS.to_vec();
    models.sort_by(|a, b| b.3.cmp(a.3));
    let models: Vec<Value> = models
        .iter()
        .map(|&(provider, id, name, date)| {
            let released = opencode_util::time::Date::parse(date).unwrap().days() * 86_400_000;
            let mut extra = json!({ "time": { "released": released } });
            if provider == "opencode" {
                extra["cost"] = json!([{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }]);
            }
            if let Some((_, family)) = FAMILIES.iter().find(|(of, _)| *of == id) {
                extra["family"] = json!(family);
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
/// The model picker's measure: keystrokes to the model a person means (characters typed, down presses from where the
/// cursor lands, and Enter) over the corpus catalog. `None` is unreachable.
#[test]
fn model_picker_corpus() {
    // (query, provider, model, keystrokes today, keystrokes with the `model-picker` experiment). The empty query means
    // the model used last; `model#variant` asks for the variant too.
    type Row = (&'static str, &'static str, &'static str, Option<usize>, Option<usize>);
    const CORPUS: &[Row] = &[
        ("", "anthropic", "claude-opus-5-5", Some(1), Some(1)),
        ("openai", "openai", "gpt-6.2-sol", Some(7), Some(7)),
        ("sol", "openai", "gpt-6.2-sol", Some(6), Some(4)),
        ("6.2", "openai", "gpt-6.2-sol", Some(5), Some(4)),
        ("luna", "openai", "gpt-6-luna", Some(5), Some(5)),
        ("opus", "anthropic", "claude-opus-5-5", Some(5), Some(5)),
        ("claude", "anthropic", "claude-fable-5-2", Some(9), Some(7)),
        ("gpt-6.2-sol", "openai", "gpt-6.2-sol", None, Some(12)),
        ("gpt-6.1-terra", "openai", "gpt-6.1-terra", None, Some(14)),
        ("openai/gpt", "openai", "gpt-6.2-sol", None, Some(11)),
        ("openai/6.2", "openai", "gpt-6.2-sol", None, Some(11)),
        ("astra high", "openai", "gpt-6-astra#high", None, Some(11)),
        ("x-ai/grok", "openrouter", "x-ai/grok-4.7", None, Some(10)),
    ];
    let (providers, models) = corpus_catalog();
    // Each row starts from a fresh state: choosing a model makes it a recent one, which ranks first.
    let measure = |config: &str| -> Vec<_> {
        CORPUS
            .iter()
            .map(|&(query, provider, id, ..)| {
                let (h, _home) = serve(providers.clone(), models.clone(), support::decode(config));
                let (id, variant) = id.split_once('#').map_or((id, None), |(id, variant)| (id, Some(variant)));
                let intended = Model::new(provider, id);
                if query.is_empty() {
                    h.tui.local.set(&intended, true);
                }
                keystrokes(&h, query, &intended, variant)
            })
            .collect()
    };
    let (off, on) = (measure("{}"), measure(PICKER));
    let measured: Vec<Row> =
        CORPUS.iter().zip(off.iter().zip(&on)).map(|(row, (off, on))| (row.0, row.1, row.2, off.0, on.0)).collect();
    let above: Vec<_> = off.iter().zip(&on).map(|(off, on)| (&off.1, &on.1)).collect();
    assert_eq!(measured, CORPUS, "the models above each intended one, off and on: {above:?}");
    let costs =
        |measured: Vec<(Option<usize>, Vec<Model>)>| measured.into_iter().map(|cost| cost.0).collect::<Vec<_>>();
    assert_eq!(costs(measure(COLLAPSE)), costs(on), "no row gets worse with older versions collapsed");
    assert!(fixtures_dir().join("../deviations/E16-model-picker.md").exists());
}

/// Keystrokes to choose `intended`, with `variant` if given, by searching `query`: Enter after 0, 1, 2, … down presses
/// until it is chosen; `None` when nothing matches or the presses wrap around. Also the models chosen before it.
fn keystrokes(
    h: &support::Harness,
    query: &str,
    intended: &Model,
    variant: Option<&str>,
) -> (Option<usize>, Vec<Model>) {
    let mut above = Vec::new();
    for downs in 0.. {
        h.tui.dialogs.clear();
        model::show(&h.tui.local, None);
        h.wait_for("esc");
        h.app.type_text(query);
        (0..downs).for_each(|_| h.app.press("down"));
        if h.app.text().contains("No results found") {
            return (None, above);
        }
        h.app.press("return");
        let model = h.tui.local.current().unwrap();
        if model == *intended && variant.is_none_or(|variant| h.tui.local.variant().as_deref() == Some(variant)) {
            return (Some(query.chars().count() + downs + 1), above);
        }
        // A model chosen before means the presses wrapped around; a recent one moves up only among those above.
        if above.contains(&model) {
            return (None, above);
        }
        above.push(model);
    }
    unreachable!()
}
/// Opens the model picker on a server with one provider and `models` in server order. The directory is the home.
fn picker(provider: Value, models: Value) -> (support::Harness, opencode_util::temp::TempDir) {
    let (h, home) = serve(json!([provider]), models, support::decode("{}"));
    model::show(&h.tui.local, None);
    h.wait_for("esc");
    (h, home)
}

/// The config that turns the `model-picker` experiment on.
const PICKER: &str = r#"{ "experimental": { "model-picker": true } }"#;

/// Mounts the TUI with `config` on a server with `providers` and `models` in server order. The directory is the home.
fn serve(providers: Value, models: Value, config: Info) -> (support::Harness, opencode_util::temp::TempDir) {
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
        config: support::config(config),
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

fn assert_no_writes(fixture: &Server) {
    let seen = fixture.seen();
    assert!(seen.iter().all(|(method, _)| method == "GET"), "a dialog sent a mutating request: {seen:?}");
    assert!(seen.iter().all(|(_, path)| !path.contains("session/stats")));
}

fn run(script: &Path, args: &[&str]) -> Value {
    let cache = std::env::temp_dir().join("opencode-rs-e16-bun-cache");
    support::bun_json(Command::new("bun").arg(script).args(args).env("BUN_RUNTIME_TRANSPILER_CACHE_PATH", cache), None)
}
