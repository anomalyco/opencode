//! Fixture-backed TUI trace checks: compares bundled script twins (`counter` for screen + dialog + storage, `title`
//! for foreground process requests) against `parity/fixtures/script/<plugin>.json`, and external ports under
//! `OPENCODE_PORTS_DIR` against `<name>/twin.trace.json`, asserting equal screen text and server requests.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_tui::{Deps, Route};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::support::{self, Harness};

type RecordedRequests = Arc<Mutex<Vec<(String, String, Value)>>>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct TuiStepTrace {
    step: String,
    screen: String,
    reads: Vec<(String, String, Value)>,
    writes: Vec<(String, String, Value)>,
}

struct RecordedHarness {
    harness: Harness,
    requests: RecordedRequests,
    steps: Vec<TuiStepTrace>,
}

impl RecordedHarness {
    fn mount_with(def: opencode_plugin::Definition, width: u16, height: u16, route: Route) -> Self {
        let log: RecordedRequests = Arc::default();
        let recorded = log.clone();
        let server = support::Fake::new(move |req| {
            recorded.lock().unwrap().push((req.method.clone(), req.path.clone(), req.body.clone()));
            // `support::base` leaves `/api/mcp`, `/api/vcs` and session inbox as 404, which makes `home_footer`
            // and the session sidebar re-fetch them on every frame.
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/api/mcp") => (200, support::list(support::DIRECTORY, json!([]))),
                ("GET", "/api/vcs") => (
                    200,
                    support::list(support::DIRECTORY, json!({ "branch": { "current": "main", "default": "main" } })),
                ),
                ("GET", "/api/session/ses_a/inbox") => (200, json!({ "data": [] })),
                _ => support::base(req, support::DIRECTORY),
            }
        });
        let harness = support::mount(width, height, Deps { route, ..support::deps(Arc::new(server)) });
        opencode_tui::plugins::host::add(&harness.tui, def);
        Self { harness, requests: log, steps: Vec::new() }
    }

    /// Draws until every task the app and the store spawned has ended and a frame changes nothing. A frame can
    /// begin a read whose request reaches the server only later, on the runtime: the home footer's first frame asks
    /// for `GET /api/mcp`, which could land after the frame that showed `Build` and miss that step's reads.
    fn settle(&self) {
        let app = &self.harness.app;
        for _ in 0..3 {
            app.advance(Duration::from_millis(16));
            app.render();
        }
        let tasks = app.runtime().metrics();
        loop {
            self.harness.wait("the app's tasks to end", || tasks.num_alive_tasks() == 0);
            let revision = self.harness.tui.data.revision();
            app.render();
            self.harness.wait("the app's tasks to end", || tasks.num_alive_tasks() == 0);
            if !app.needs_frame() && self.harness.tui.data.revision() == revision {
                return;
            }
        }
    }

    fn record(&mut self, step: &str) {
        self.settle();
        let screen = self
            .harness
            .app
            .text()
            .lines()
            .map(|line| line.split("Ask anything").next().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        let mut reads = Vec::new();
        let mut writes = Vec::new();
        for req in self.requests.lock().unwrap().iter().cloned() {
            if req.0 == "GET" || req.1.ends_with("/get") {
                reads.push(req);
            } else {
                writes.push(req);
            }
        }
        // Concurrent startup fetches and periodic polls may arrive in any order or count.
        reads.sort_by_key(|(m, p, b)| (m.clone(), p.clone(), b.to_string()));
        reads.dedup();
        self.steps.push(TuiStepTrace { step: step.to_owned(), screen, reads, writes });
    }

    fn wait_for(&mut self, text: &str) {
        self.harness.wait_for(text);
        self.record(&format!("wait_for({text})"));
    }

    fn wait_gone(&mut self, text: &str) {
        self.harness.wait_gone(text);
        self.record(&format!("wait_gone({text})"));
    }

    fn dispatch(&mut self, command: &str, input: Option<&str>) {
        _ = self.harness.tui.keymap.dispatch(command, input);
        self.record(&format!("dispatch({command})"));
    }

    fn press(&mut self, key: &str) {
        self.harness.app.press(key);
        self.record(&format!("press({key})"));
    }
}

fn read_tui_steps(name: &str, case: &str) -> Vec<TuiStepTrace> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../parity/fixtures/script").join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    let doc: Value = serde_json::from_str(&text).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    serde_json::from_value(doc["tui"]["cases"][case]["steps"].clone())
        .unwrap_or_else(|err| panic!("{}: missing tui.cases.{case}.steps: {err}", path.display()))
}

fn assert_tui_steps_match(expected: &[TuiStepTrace], actual: &[TuiStepTrace], label: &str) {
    assert_eq!(expected.len(), actual.len(), "{label}: step count differs");
    for (exp, act) in expected.iter().zip(actual.iter()) {
        assert_eq!(exp.step, act.step, "{label}: step name differs");
        assert_eq!(exp.screen, act.screen, "{label}: screens differ after step {:?}", act.step);
        assert_eq!(exp.reads, act.reads, "{label}: server reads differ after step {:?}", act.step);
        assert_eq!(exp.writes, act.writes, "{label}: server writes differ after step {:?}", act.step);
    }
}

fn script_def(rel: &str) -> opencode_plugin::Definition {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    opencode_plugin::script::define(&opencode_plugin::script::read(&dir).unwrap(), None).unwrap().0
}

#[test]
fn counter_twins_match_in_the_tui() {
    let expected = read_tui_steps("counter", "default");
    let mut h = RecordedHarness::mount_with(
        script_def("../plugin/examples/script/counter"),
        170,
        30,
        Route::Session { id: "ses_a".into() },
    );
    h.wait_for("Fix the parser");
    for _ in 0..3 {
        _ = h.harness.tui.keymap.dispatch("counter.count", None);
        h.settle();
    }
    h.wait_for("Counted 3");
    _ = h.harness.tui.keymap.dispatch("counter.reset", None);
    h.wait_for("The count is 3.");
    h.harness.app.press("return");
    h.harness.wait_for("The count is 0");
    h.wait_for("Counted 0");
    assert_tui_steps_match(&expected, &h.steps, "counter");
}

#[test]
fn title_twins_match_in_the_tui() {
    let expected = read_tui_steps("title", "default");
    let mut h = RecordedHarness::mount_with(script_def("../../parity/plugins/title"), 80, 24, Route::Home);
    h.wait_for("Build");
    _ = h.harness.tui.keymap.dispatch("p0b.title", None);
    _ = h.harness.tui.keymap.dispatch("p0b.long", None);
    #[cfg(unix)]
    {
        _ = h.harness.tui.keymap.dispatch("p0b.p0brun", Some("exit 3"));
        h.wait_for(r#"p0b exit {"code":3}"#);
        _ = h.harness.tui.keymap.dispatch("p0b.p0btwice", Some("exit 4"));
        h.wait_for(r#"p0b exit {"code":4}"#);
    }
    assert_tui_steps_match(&expected[..h.steps.len()], &h.steps, "title");
}

#[derive(Deserialize)]
struct PortsTuiFile {
    #[serde(default)]
    tui: Option<PortsTuiSpec>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PortsTuiSpec {
    #[serde(default = "default_width")]
    width: u16,
    #[serde(default = "default_height")]
    height: u16,
    #[serde(default)]
    route: PortsTuiRoute,
    #[serde(default)]
    options: Option<Value>,
    steps: Vec<PortsTuiStep>,
}

fn default_width() -> u16 {
    80
}

fn default_height() -> u16 {
    24
}

#[derive(Default, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum PortsTuiRoute {
    #[default]
    Home,
    Session {
        id: String,
    },
    Plugin {
        id: String,
        name: String,
    },
}

impl From<PortsTuiRoute> for Route {
    fn from(route: PortsTuiRoute) -> Self {
        match route {
            PortsTuiRoute::Home => Self::Home,
            PortsTuiRoute::Session { id } => Self::Session { id: id.into() },
            PortsTuiRoute::Plugin { id, name } => Self::Plugin { id, name },
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum PortsTuiStep {
    WaitFor {
        text: String,
    },
    WaitGone {
        text: String,
    },
    Dispatch {
        command: String,
        #[serde(default)]
        input: Option<String>,
    },
    Press {
        key: String,
    },
}

fn run_ports_tui(def: opencode_plugin::Definition, tui: PortsTuiSpec) -> Vec<TuiStepTrace> {
    let mut h = RecordedHarness::mount_with(def, tui.width, tui.height, tui.route.into());
    for step in tui.steps {
        match step {
            PortsTuiStep::WaitFor { text } => h.wait_for(&text),
            PortsTuiStep::WaitGone { text } => h.wait_gone(&text),
            PortsTuiStep::Dispatch { command, input } => h.dispatch(&command, input.as_deref()),
            PortsTuiStep::Press { key } => h.press(&key),
        }
    }
    h.steps
}

#[test]
fn ports_twins_match_in_the_tui() {
    let Some(root) = std::env::var_os("OPENCODE_PORTS_DIR").filter(|value| !value.is_empty()).map(PathBuf::from) else {
        eprintln!("skipped: OPENCODE_PORTS_DIR is not set");
        return;
    };
    assert!(root.is_dir(), "OPENCODE_PORTS_DIR {} is not a directory", root.display());
    let filter: Option<HashSet<String>> = std::env::var("OPENCODE_PORTS_ONLY")
        .ok()
        .filter(|value| !value.is_empty())
        .map(|list| list.split(',').map(|item| item.trim().to_owned()).filter(|item| !item.is_empty()).collect());
    let mut plugins: Vec<(String, PathBuf)> = std::fs::read_dir(&root)
        .unwrap_or_else(|err| panic!("{}: {err}", root.display()))
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?.to_owned();
            if let Some(allowed) = &filter
                && !allowed.contains(&name)
            {
                return None;
            }
            (path.join("script").is_dir() && path.join("twin.json").is_file() && path.join("twin.trace.json").is_file())
                .then_some((name, path))
        })
        .collect();
    plugins.sort_by(|(a, _), (b, _)| a.cmp(b));

    let mut checked = 0usize;
    for (name, dir) in plugins {
        let text =
            std::fs::read_to_string(dir.join("twin.json")).unwrap_or_else(|err| panic!("{name}/twin.json: {err}"));
        let parsed: PortsTuiFile =
            serde_json::from_str(&text).unwrap_or_else(|err| panic!("{name}/twin.json (tui): {err}"));
        let Some(tui) = parsed.tui else {
            continue;
        };
        let options = tui.options.as_ref().map(ToString::to_string);
        let trace_text = std::fs::read_to_string(dir.join("twin.trace.json"))
            .unwrap_or_else(|err| panic!("{name}/twin.trace.json: {err}"));
        let recorded: Value =
            serde_json::from_str(&trace_text).unwrap_or_else(|err| panic!("{name}/twin.trace.json: {err}"));
        let expected: Vec<TuiStepTrace> = serde_json::from_value(recorded["tui"]["steps"].clone())
            .unwrap_or_else(|err| panic!("{name}/twin.trace.json: missing tui.steps: {err}"));
        let script_def = opencode_plugin::script::define(
            &opencode_plugin::script::read(&dir.join("script")).unwrap_or_else(|err| panic!("{name}/script: {err}")),
            options.as_deref(),
        )
        .unwrap_or_else(|err| panic!("{name}/script: {err}"))
        .0;
        let actual = run_ports_tui(script_def, tui);
        assert_tui_steps_match(&expected, &actual, &name);
        eprintln!("ports-tui-twin ok: {name}");
        checked += 1;
    }
    eprintln!("ports-tui-twin: {checked} plugin(s) passed");
}
