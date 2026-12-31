//! Integration dialogs and their credential requests.

use crate::support::{self, Fake, Harness, Log, WAIT, deref_harness, list};

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_api::generated::IntegrationID;
use opencode_tui::{Args, Deps, Route};
use serde_json::{Value, json};

const DIRECTORY: &str = "/tmp/opencode/app";
const QUERY: &str = "location%5Bdirectory%5D=%2Ftmp%2Fopencode%2Fapp";

type Logged = (String, String, Value);

fn credential(id: &str, label: &str, status: Option<Value>) -> Value {
    let mut value = json!({ "type": "credential", "id": id, "label": label, "method": "key" });
    if let Some(status) = status {
        value["status"] = status;
    }
    value
}

fn integrations() -> Value {
    json!([
        {
            "id": "opencode", "name": "OpenCode Console",
            "methods": [{ "type": "oauth", "id": "device", "label": "Sign in with OpenCode" }],
            "connections": [credential("cred_work", "work", None), credential("cred_home", "home", None)],
        },
        // Hidden: OpenCode Go is listed only once a Go key is saved.
        {
            "id": "opencode-go", "name": "OpenCode Go",
            "methods": [{ "type": "key" }],
            "connections": [{ "type": "env", "name": "OPENCODE_API_KEY" }],
        },
        {
            "id": "openai", "name": "OpenAI",
            "methods": [
                { "type": "key", "label": "API key" },
                { "type": "oauth", "id": "browser", "label": "ChatGPT Plus/Pro" },
            ],
            "connections": [],
        },
        {
            "id": "anthropic", "name": "Anthropic",
            "methods": [{ "type": "key" }],
            "connections": [credential("cred_ant", "personal", Some(json!({ "status": "expired", "message": "Expired" })))],
        },
        {
            "id": "claude-agent", "name": "Claude Agent",
            "methods": [{ "type": "key" }],
            "connections": [],
        },
        {
            "id": "github-copilot", "name": "GitHub Copilot",
            "methods": [{
                "type": "oauth", "id": "device", "label": "Sign in with GitHub",
                "form": [{
                    "key": "deployment", "type": "string", "title": "Deployment", "required": true,
                    "options": [
                        { "value": "github.com", "label": "GitHub.com", "description": "Public" },
                        { "value": "enterprise", "label": "GitHub Enterprise" },
                    ],
                }],
            }],
            "connections": [],
        },
        {
            "id": "acme", "name": "Acme",
            "methods": [{ "type": "key" }, { "type": "env", "names": ["ACME_KEY"] }],
            "connections": [{ "type": "env", "name": "ACME_KEY" }],
        },
        { "id": "zed", "name": "Zed", "methods": [{ "type": "env", "names": ["ZED_KEY"] }], "connections": [] },
        {
            "id": "mcp_notion", "name": "Notion", "metadata": { "source": "mcp" },
            "methods": [{ "type": "oauth", "id": "mcp", "label": "Sign in" }],
            "connections": [],
        },
    ])
}

fn attempt() -> Value {
    json!({
        "attemptID": "att_1", "url": "https://github.com/login/device", "instructions": "Enter code ABCD-1234",
        "mode": "auto", "time": { "created": 1, "expires": 2 },
    })
}

const GOOGLE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth?client_id=680186431664-n77kagmc2shlutibutg718vdv027dpl1.apps.googleusercontent.com&redirect_uri=http%3A%2F%2F127.0.0.1%3A53682%2Foauth2callback&response_type=code&scope=openid+email+profile+https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fgenerative-language.peruserquota&code_challenge=p9FhV2s6wQ4tY7uZ1aB3cD5eF7gH9iJkLmNoPqRsTuVwXyZ0123456789&code_challenge_method=S256&state=v1B2n3M4k5L6j7H8g9F0eDcBa98ZyxWvuTsrQpoNmlKjIh&nonce=a1B2c3D4e5F6g7H8i9J0kLmNoPqRsTuVwXyZ0123456789";
const GOOGLE_NOTICE: &str = "Requests on your Google AI Ultra plan follow Google's Unpaid Services Terms: Google logs prompts, code and \
     responses to improve its models, including through human review. \
     https://ai.google.dev/gemini-api/terms#unpaid-services";

fn google() -> Value {
    json!([{
        "id": "google-ai-plan", "name": "Google AI Ultra plan",
        "methods": [{ "type": "oauth", "id": "google", "label": "Sign in with Google (AI Ultra)" }],
        "connections": [],
    }])
}

fn fake(
    integrations: Arc<Mutex<Value>>,
    models: Arc<Mutex<Value>>,
    status: Arc<Mutex<Value>>,
    usage_gate: Arc<Mutex<()>>,
    mode: &'static str,
) -> Fake {
    Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/location") => (
            200,
            json!({ "directory": DIRECTORY, "project": { "id": "proj_app", "directory": DIRECTORY, "canonical": DIRECTORY } }),
        ),
        ("GET", "/api/integration") => (200, list(DIRECTORY, integrations.lock().unwrap().clone())),
        ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
        ("GET", "/api/model") => (200, list(DIRECTORY, models.lock().unwrap().clone())),
        ("GET", "/api/provider") => (
            200,
            list(
                DIRECTORY,
                json!([{
                    "id": "openai", "integrationID": "openai", "name": "OpenAI", "activation": "auto", "package": "openai",
                }]),
            ),
        ),
        ("GET", "/api/mcp") => (
            200,
            list(
                DIRECTORY,
                json!([{
                    "name": "linear", "integrationID": "mcp_linear",
                    "status": { "status": "needs_auth", "error": "Authentication required" },
                }]),
            ),
        ),
        ("GET", "/api/experimental/usage/limits") => {
            drop(usage_gate.lock());
            (200, list(DIRECTORY, Value::Null))
        }
        ("POST", "/api/integration/anthropic/connect/key") => {
            (400, json!({ "_tag": "BadRequest", "message": "Invalid API key" }))
        }
        ("POST", path) if path.ends_with("/connect/oauth") => {
            let mut attempt = attempt();
            attempt["time"] = status.lock().unwrap()["time"].clone();
            attempt["mode"] = json!(if mode == "paste" { "auto" } else { mode });
            if mode == "paste" {
                attempt["paste"] = json!(true);
            }
            // "google" carries the plan's notice; "google-none" is the same sign-in without one.
            if mode.starts_with("google") {
                attempt["mode"] = json!("auto");
                attempt["paste"] = json!(true);
                attempt["instructions"] = json!("Complete Google sign-in in your browser.");
                if mode == "google" {
                    attempt["notice"] = json!(GOOGLE_NOTICE);
                }
                if mode == "google-long" {
                    attempt["notice"] = json!(GOOGLE_NOTICE);
                    attempt["url"] = json!(GOOGLE_URL);
                }
            }
            (200, list(DIRECTORY, attempt))
        }
        ("POST", path) if path.ends_with("/connect/command") => {
            (200, list(DIRECTORY, json!({ "attemptID": "att_cmd", "time": status.lock().unwrap()["time"] })))
        }
        ("GET", path) if path.contains("/connect/") => {
            let status = status.lock().unwrap().clone();
            // A status with a tag is an error reply.
            if status["_tag"].is_string() { (404, status) } else { (200, list(DIRECTORY, status)) }
        }
        ("POST" | "PATCH" | "DELETE", _) => (204, Value::Null),
        _ => support::base(seen, DIRECTORY),
    })
}

fn pending() -> Value {
    json!({ "status": "pending", "time": { "created": 1, "expires": 2 } })
}

struct Kit {
    harness: Harness,
    integrations: Arc<Mutex<Value>>,
    models: Arc<Mutex<Value>>,
    status: Arc<Mutex<Value>>,
    usage_gate: Arc<Mutex<()>>,
    log: Log,
    opened: Rc<RefCell<Vec<String>>>,
    _home: opencode_util::temp::TempDir,
}

deref_harness!(Kit);

impl Kit {
    fn new() -> Self {
        Self::with(integrations(), "auto")
    }

    fn with(integrations: Value, mode: &'static str) -> Self {
        Self::sized(integrations, mode, 100, 40)
    }

    fn sized(integrations: Value, mode: &'static str, width: u16, height: u16) -> Self {
        let home = opencode_util::temp::tempdir().unwrap();
        let integrations = Arc::new(Mutex::new(integrations));
        let models = Arc::new(Mutex::new(json!([support::model("openai", "m", "Model M")])));
        let status = Arc::new(Mutex::new(pending()));
        let usage_gate = Arc::new(Mutex::new(()));
        let fake = fake(integrations.clone(), models.clone(), status.clone(), usage_gate.clone(), mode);
        let log = fake.log();
        let deps = Deps {
            directory: DIRECTORY.into(),
            config: support::config(support::decode(r#"{ "theme": { "name": "opencode", "mode": "dark" } }"#)),
            roots: support::roots(support::home_paths(home.path()), "test"),
            route: Route::Home,
            ..support::deps(Arc::new(fake))
        };
        let harness = support::mount_on(support::dark_app(width, height), deps, Args::default());
        // Never a browser: record what would open.
        let opened = Rc::new(RefCell::new(Vec::new()));
        {
            let opened = opened.clone();
            *harness.tui.local.open_url.borrow_mut() = Rc::new(move |url: &str| {
                opened.borrow_mut().push(url.to_owned());
                Ok(())
            });
        }
        harness.tui.local.auto_open_browser.set(false);
        let kit = Self { harness, integrations, models, status, usage_gate, log, opened, _home: home };
        kit.wait_for("Model M");
        // The integrations are read at startup, so the dialog opens on the list.
        let read = kit.app.wait_until(WAIT, || kit.tui.local.integrations().is_some());
        assert!(read, "the integrations were never read");
        kit
    }

    fn connect(&self) {
        self.tui.keymap.dispatch("provider.connect", None);
        self.wait_for("Connect an integration");
    }

    /// Waits for `condition`, moving the manual clock past each 500 ms poll.
    fn poll_until(&self, condition: impl Fn() -> bool) -> bool {
        for _ in 0..20 {
            if self.app.wait_until(Duration::from_millis(100), &condition) {
                return true;
            }
            self.app.advance(Duration::from_millis(500));
        }
        false
    }

    fn down(&self, count: usize) {
        for _ in 0..count {
            self.app.press("down");
        }
    }

    /// Mutating requests, in order, with their bodies.
    fn writes(&self) -> Vec<Logged> {
        let log = self.log.lock().unwrap();
        log.iter()
            .filter(|seen| seen.method != "GET")
            .map(|seen| (seen.method.clone(), seen.url(), seen.body.clone()))
            .collect()
    }

    fn wait_writes(&self, count: usize) -> Vec<Logged> {
        let found = self.app.wait_until(WAIT, || self.writes().len() >= count);
        assert!(found, "fewer than {count} writes: {:?}", self.writes());
        self.writes()
    }

    fn reads(&self, prefix: &str) -> usize {
        self.log.lock().unwrap().iter().filter(|seen| seen.method == "GET" && seen.url().starts_with(prefix)).count()
    }
}

fn write(method: &str, path: &str, body: Value) -> Logged {
    (method.into(), path.into(), body)
}

#[test]
fn integrations_match_typescript() {
    let kit = Kit::new();
    let command = kit
        .tui
        .keymap
        .commands()
        .into_iter()
        .find(|command| command.id == "provider.connect")
        .expect("provider.connect is not registered");
    let slash = command.slash.as_ref().expect("provider.connect has a slash command");
    assert_eq!(slash.name, "connect");
    assert_eq!(slash.aliases, ["login", "auth"]);
    assert_eq!(command.group.as_deref(), Some("Integration"));

    kit.connect();
    kit.wait_for("Acme");
    kit.only_dialog();
    support::wait_fixture(&kit.app, "E.17a/list");
    kit.app.press("up");
    support::wait_fixture(&kit.app, "E.17a/list-end");

    let open_with = |mode: &'static str, keys: &[&str], text: &str, fixture: &str| {
        let kit = Kit::with(integrations(), mode);
        kit.connect();
        for key in keys {
            kit.app.press(key);
        }
        kit.wait_for(text);
        kit.only_dialog();
        support::wait_fixture(&kit.app, fixture);
    };
    let open = |keys: &[&str], text: &str, fixture: &str| open_with("auto", keys, text, fixture);
    open(&["return"], "Connected accounts", "E.17a/accounts");
    open(&["down", "return"], "Connect OpenAI", "E.17a/methods");
    open(&["down", "return", "down", "return"], "Submit", "E.17a/key");
    open(&["down", "down", "down", "return"], "Deployment", "E.17a/form");
    open(&["down", "down", "down", "return", "return"], "Waiting for authorization", "E.17a/oauth");
    open_with("code", &["down", "return", "return"], "Authorization code", "E.17a/oauth-code");
    open_with("paste", &["down", "return", "return"], "Redirect URL", "E.17a/oauth-paste");
}

#[test]
fn search_matches_integrations_by_id_as_well_as_name() {
    let kit = Kit::with(
        json!([
            { "id": "acme", "name": "Acme", "methods": [{ "type": "key" }], "connections": [] },
            { "id": "google", "name": "Gemini API key", "methods": [{ "type": "key" }], "connections": [] },
            {
                "id": "google-ai-plan", "name": "Google AI Ultra plan",
                "methods": [{ "type": "oauth", "id": "google", "label": "Sign in with Google (AI Ultra)" }],
                "connections": [],
            },
        ]),
        "auto",
    );
    kit.connect();
    kit.wait_for("Acme");
    kit.app.type_text("google");
    kit.wait_gone("Acme");
    kit.wait_for_all(&["Gemini API key", "Google AI Ultra plan"]);
}

#[test]
fn opencode_picker_matches_aliases_recommends_oauth_and_links_key_prompt() {
    let mut list = integrations();
    list[0] = json!({ "id": "opencode", "name": "OpenCode", "connections": [], "methods": [
        { "type": "oauth", "id": "console", "label": "OpenCode account" },
        { "type": "key", "label": "API key (service account)" },
    ] });
    let kit = Kit::with(list, "auto");
    for query in ["console", "go", "zen", "plus", "account"] {
        kit.connect();
        kit.wait_for("Anthropic");
        kit.app.type_text(query);
        kit.wait_gone("Anthropic");
        assert!(kit.app.text().contains("OpenCode"), "{query}");
        kit.app.press("escape");
    }
    kit.connect();
    let has_rec = |s: &str, k: &str| s.lines().find(|l| l.contains(k)).unwrap().contains("Recommended");
    assert!(!has_rec(&kit.app.text(), "OpenCode"));
    kit.app.press("return");
    let methods = kit.wait_for("Connect OpenCode");
    assert!(has_rec(&methods, "OpenCode account") && !has_rec(&methods, "API key"));
    kit.down(1);
    kit.app.press("return");
    kit.wait_for_all(&["Create a key at", "https://opencode.ai/console"]);
}

#[test]
fn search_matches_google_ai_ultra_plan_by_search_terms() {
    for query in ["agy", "anti", "antigravity"] {
        let kit = Kit::with(
            json!([
                { "id": "acme", "name": "Acme", "methods": [{ "type": "key" }], "connections": [] },
                { "id": "google", "name": "Gemini API key", "methods": [{ "type": "key" }], "connections": [] },
                {
                    "id": "google-ai-plan", "name": "Google AI Ultra plan",
                    "methods": [{ "type": "oauth", "id": "google", "label": "Sign in with Google (AI Ultra)" }],
                    "connections": [],
                },
            ]),
            "auto",
        );
        kit.connect();
        kit.wait_for("Acme");
        kit.app.type_text(query);
        kit.wait_gone("Acme");
        kit.wait_for("Google AI Ultra plan");
        assert!(!kit.app.text().contains("Gemini API key"), "unexpected match for {query}:\n{}", kit.app.text());
    }

    let kit = Kit::with(
        json!([
            { "id": "acme", "name": "Acme", "methods": [{ "type": "key" }], "connections": [] },
            { "id": "google", "name": "Gemini API key", "methods": [{ "type": "key" }], "connections": [] },
            {
                "id": "google-ai-plan", "name": "Google AI Ultra plan",
                "methods": [{ "type": "oauth", "id": "google", "label": "Sign in with Google (AI Ultra)" }],
                "connections": [],
            },
        ]),
        "auto",
    );
    kit.connect();
    kit.wait_for("Acme");
    kit.app.type_text("gemini");
    kit.wait_gone("Acme");
    kit.wait_for_all(&["Gemini API key", "Google AI Ultra plan"]);
    let screen = kit.app.text();
    assert!(
        screen.find("Gemini API key") < screen.find("Google AI Ultra plan"),
        "expected Gemini API key before Google AI Ultra plan:\n{screen}"
    );
}

#[test]
fn wraps_the_full_sign_in_notice_and_keeps_the_paste_prompt_whole() {
    for (width, height) in [(100, 40), (80, 24)] {
        let kit = Kit::sized(google(), "google", width, height);
        kit.connect();
        kit.wait_for("Google AI Ultra plan");
        kit.app.press("return");
        kit.wait_for("Redirect URL");
        let shown = kit.app.wait_until(WAIT, || {
            let screen = kit.app.text();
            screen.contains("human review")
                && screen.contains("Unpaid Services Terms")
                && screen.contains("Redirect URL")
                && screen.contains("Submit")
        });
        assert!(shown, "the notice never showed at {width}x{height}:\n{}", kit.app.text());
        let screen = kit.app.text();
        assert!(screen.contains("Requests on your Google AI Ultra plan follow"), "{screen}");
        assert!(screen.contains("Google logs prompts"), "{screen}");
        assert!(screen.contains("https://ai.google.dev/gemini"), "{screen}");
        assert!(screen.contains("terms#unpaid-services"), "{screen}");
        assert!(screen.contains("https://github.com/login/device"), "{screen}");
    }
}

#[test]
fn fits_the_wrapped_notice_url_field_and_submit_at_60x20() {
    let kit = Kit::sized(google(), "google", 60, 20);
    kit.connect();
    kit.wait_for("Google AI Ultra plan");
    kit.app.press("return");
    let shown = kit.app.wait_until(WAIT, || {
        let screen = kit.app.text();
        screen.contains("human review")
            && screen.contains("Redirect URL")
            && screen.contains("https://github.com/login/device")
            && screen.contains("Submit")
    });
    assert!(shown, "the prompt never fitted at 60x20:\n{}", kit.app.text());
}

#[test]
fn needs_17_rows_at_60_columns_to_show_the_field_and_submit() {
    let open = |height| {
        let kit = Kit::sized(google(), "google", 60, height);
        kit.connect();
        kit.wait_for("Google AI Ultra plan");
        kit.app.press("return");
        kit.wait_for("Redirect URL");
        let shown = kit.app.wait_until(WAIT, || kit.app.text().contains("human review"));
        assert!(shown, "the notice never showed at 60x{height}:\n{}", kit.app.text());
        kit
    };
    // 17 rows is the first height that fits the whole prompt at 60 columns.
    assert!(open(17).app.text().contains("Submit"));
    // One row short: the notice and the field are there, the footer is cut.
    let short = open(16);
    assert!(short.app.text().contains("Redirect URL"), "{}", short.app.text());
    assert!(!short.app.text().contains("Submit"), "{}", short.app.text());
}

#[test]
fn a_sign_in_without_a_notice_shows_no_notice_row() {
    let kit = Kit::with(google(), "paste");
    kit.connect();
    kit.wait_for("Google AI Ultra plan");
    kit.app.press("return");
    let screen = kit.wait_for("Redirect URL");
    assert!(!screen.contains("Unpaid Services Terms"), "{screen}");
}

#[test]
fn caps_the_long_google_link_at_two_rows_while_the_prompt_stays_whole() {
    for (width, height) in [(100, 40), (80, 24), (60, 20)] {
        let kit = Kit::sized(google(), "google-long", width, height);
        kit.connect();
        kit.wait_for("Google AI Ultra plan");
        kit.app.press("return");
        let shown = kit.app.wait_until(WAIT, || {
            let screen = kit.app.text();
            screen.contains("https://accounts.google.com")
                && screen.contains("human review")
                && screen.contains("Redirect URL")
                && screen.contains("Submit")
        });
        assert!(shown, "the prompt never fitted at {width}x{height}:\n{}", kit.app.text());
        let screen = kit.app.text();
        let rows: Vec<&str> = screen.lines().collect();
        let first = rows.iter().position(|row| row.contains("https://accounts.google.com")).unwrap();
        // The link keeps two rows, and the second carries an ellipsis because the URL is longer.
        assert!(rows[first + 1].contains('…'), "{screen}");
        // Only the two capped rows are drawn; the rest of the URL stays in the copy, open and hyperlink actions.
        assert!(!screen.contains("nonce="), "{screen}");
        // Skip the app visible to the dialog's left; both link rows start at the same column.
        let column = rows[first].find("https").unwrap();
        let second: String = rows[first + 1].chars().skip(column).collect();
        assert!(rows[first].chars().skip(column).count() <= 54, "{screen}");
        assert!(second.trim_end().chars().count() <= 54, "{screen}");
    }
}

#[test]
fn an_api_key_connects_and_opens_the_provider_models() {
    let kit = Kit::new();
    kit.connect();
    kit.down(1);
    kit.app.press("return");
    kit.wait_for("Connect OpenAI");
    kit.down(1);
    kit.app.press("return");
    kit.wait_for("Submit");
    kit.app.press("return");
    kit.app.type_text("sk-test");
    // Counted before the submit: the catalog read after it can land during the key press.
    let integration_reads = kit.reads("/api/integration");
    kit.app.press("return");
    assert_eq!(
        kit.wait_writes(1),
        [write("POST", &format!("/api/integration/openai/connect/key?{QUERY}"), json!({ "key": "sk-test" }))]
    );
    kit.wait_for("Connected OpenAI");
    // The catalog is read again, then the model dialog of the connected provider opens. The home footer
    // already shows "Model M", so wait for the dialog's search.
    kit.wait_for("Search models");
    kit.wait_for("Model M");
    assert!(kit.reads("/api/integration") > integration_reads);
    assert!(kit.tui.dialogs.is_open());
}

#[test]
fn a_rejected_key_shows_the_error_and_stays() {
    let kit = Kit::new();
    kit.connect();
    kit.down(2);
    kit.app.press("return");
    kit.wait_for("Connected accounts");
    kit.down(1);
    kit.app.press("return");
    kit.wait_for("Connect Anthropic");
    kit.app.type_text("bad");
    kit.app.press("return");
    let shown = kit.wait_for("Invalid API key");
    assert!(!shown.contains("BadRequest") && kit.tui.dialogs.is_open(), "{shown}");
    assert_eq!(
        kit.writes(),
        [write("POST", &format!("/api/integration/anthropic/connect/key?{QUERY}"), json!({ "key": "bad" }))]
    );
}

#[test]
fn oauth_sends_the_form_answer_opens_the_sink_and_completes() {
    let kit = Kit::new();
    kit.tui.local.auto_open_browser.set(true);
    kit.tui.local.load_usage(false);
    assert!(kit.app.wait_until(WAIT, || kit.tui.local.usage().is_some()));
    kit.connect();
    kit.down(3);
    kit.app.press("return");
    kit.wait_for("Deployment");
    kit.app.press("return");
    kit.wait_for("Waiting for authorization");
    assert_eq!(
        kit.writes(),
        [write(
            "POST",
            &format!("/api/integration/github-copilot/connect/oauth?{QUERY}"),
            json!({ "methodID": "device", "answer": { "deployment": "github.com" } })
        )]
    );
    assert_eq!(*kit.opened.borrow(), ["https://github.com/login/device"]);
    kit.app.press("return");
    assert_eq!(kit.opened.borrow().len(), 2);
    let screen = kit.app.text();
    let (y, x) = screen
        .lines()
        .enumerate()
        .find_map(|(y, line)| {
            let x = line.find("https://github.com/login/device")?;
            Some((y, line[..x].chars().count()))
        })
        .unwrap();
    kit.app.click(x as u16 + 2, y as u16);
    assert_eq!(kit.opened.borrow().len(), 3);
    assert!(kit.app.text().contains("Waiting for authorization"));
    // `TestApp` has no terminal, so the copy fails with a toast (the live run copies).
    kit.app.press("c");
    kit.wait_for("Failed to copy to clipboard");
    // The status is polled until the browser finishes.
    let polls = || kit.reads("/api/integration/github-copilot/connect/oauth/att_1");
    let polled = kit.poll_until(|| polls() >= 2);
    assert!(polled, "polled {} times", polls());
    let hold = kit.usage_gate.lock().unwrap();
    *kit.status.lock().unwrap() = json!({ "status": "complete", "time": { "created": 1, "expires": 2 } });
    assert!(kit.poll_until(|| kit.app.text().contains("Connected GitHub Copilot")));
    assert!(kit.app.wait_until(WAIT, || kit.reads("/api/experimental/usage/limits") == 2));
    drop(hold);
    assert_eq!(kit.writes().len(), 1);
}

#[test]
fn closing_a_pending_oauth_cancels_it() {
    let kit = Kit::new();
    kit.connect();
    kit.down(3);
    kit.app.press("return");
    kit.wait_for("Deployment");
    kit.app.press("return");
    kit.wait_for("Waiting for authorization");
    kit.app.press("escape");
    let writes = kit.wait_writes(2);
    assert_eq!(
        writes[1],
        write("DELETE", &format!("/api/integration/github-copilot/connect/oauth/att_1?{QUERY}"), Value::Null)
    );
    assert!(!kit.tui.dialogs.is_open());
    // Escape on the form's first field cancels the connect without a request.
    kit.connect();
    kit.down(3);
    kit.app.press("return");
    kit.wait_for("Deployment");
    kit.app.press("escape");
    assert!(!kit.tui.dialogs.is_open());
    assert_eq!(kit.writes().len(), 2);
}

#[test]
fn a_failed_status_check_cancels_the_sign_in_unless_its_integration_is_not_loaded() {
    let mut list = integrations();
    list[7]["methods"] = json!([{ "type": "command", "id": "login", "label": "Log in", "command": ["zed"] }]);
    let failed = |tag: &str, expires: f64| json!({ "_tag": tag, "message": "Not found", "time": { "created": 1, "expires": expires } });
    for (id, attempt) in [("mcp_notion", "oauth/att_1"), ("zed", "command/att_cmd")] {
        for expires in [2.0, f64::MAX] {
            let path = format!("/api/integration/{id}/connect/{attempt}");
            let kit = Kit::with(list.clone(), "auto");
            *kit.status.lock().unwrap() = failed("IntegrationNotFoundError", expires);
            opencode_tui::dialogs::integration::show_auto_connect(&kit.tui, &IntegrationID(id.into()), None);
            if expires == f64::MAX {
                // The third check follows a second reply that still had no integration.
                assert!(kit.poll_until(|| kit.reads(&path) >= 3), "{id}: the status was not checked again");
                *kit.status.lock().unwrap() = failed("IntegrationAttemptNotFoundError", expires);
            }
            assert!(kit.poll_until(|| kit.writes().len() == 2), "{id}: the attempt was not cancelled");
            assert_eq!(kit.writes()[1], write("DELETE", &format!("{path}?{QUERY}"), Value::Null));
            let shown = kit.wait_for("Not found");
            assert!(!shown.contains("Error:") && !kit.tui.dialogs.is_open(), "{shown}");
        }
    }
}

#[test]
fn a_pasted_code_completes_the_oauth() {
    let kit = Kit::with(integrations(), "code");
    kit.connect();
    kit.down(1);
    kit.app.press("return");
    kit.wait_for("Connect OpenAI");
    kit.app.press("return");
    kit.wait_for("Authorization code");
    kit.app.type_text("abc123");
    kit.app.press("return");
    kit.wait_for("Connected OpenAI");
    assert_eq!(
        kit.writes(),
        [
            write("POST", &format!("/api/integration/openai/connect/oauth?{QUERY}"), json!({ "methodID": "browser" })),
            write(
                "POST",
                &format!("/api/integration/openai/connect/oauth/att_1/complete?{QUERY}"),
                json!({ "code": "abc123" })
            ),
        ]
    );
}

#[test]
fn a_pasted_redirect_url_completes_an_automatic_oauth() {
    let kit = Kit::with(integrations(), "paste");
    kit.connect();
    kit.down(1);
    kit.app.press("return");
    kit.wait_for("Connect OpenAI");
    kit.app.press("return");
    let screen = kit.wait_for("Redirect URL");
    assert!(screen.contains("Waiting for authorization… Press enter to open the"), "{screen}");
    assert!(screen.contains("copy link"), "{screen}");
    assert!(kit.opened.borrow().is_empty());
    kit.app.press("return");
    assert!(kit.app.wait_until(WAIT, || kit.opened.borrow().len() == 1), "{:?}", kit.opened.borrow());
    kit.app.type_text("http://localhost:1455/cb?code=abc");
    kit.app.press("return");
    let writes = kit.wait_writes(2);
    assert_eq!(
        writes[1],
        write(
            "POST",
            &format!("/api/integration/openai/connect/oauth/att_1/complete?{QUERY}"),
            json!({ "code": "http://localhost:1455/cb?code=abc" })
        )
    );
    *kit.status.lock().unwrap() = json!({ "status": "complete", "time": { "created": 1, "expires": 2 } });
    assert!(kit.poll_until(|| kit.app.text().contains("Connected OpenAI")), "{}", kit.app.text());
}

#[test]
fn accounts_activate_rename_and_remove() {
    let kit = Kit::new();
    kit.connect();
    kit.app.press("return");
    kit.wait_for("Connected accounts");
    // Accounts are sorted by label: home, work. "work" is active (first in the connections).
    kit.down(1);
    kit.wait_for("rename");
    kit.app.press("return");
    kit.wait_writes(1);
    kit.app.press("ctrl+r");
    kit.wait_for("Rename account");
    for _ in 0..4 {
        kit.app.press("backspace");
    }
    kit.app.type_text("laptop");
    kit.app.press("return");
    kit.wait_writes(2);
    kit.wait_for("Connected accounts");
    // Remove: the first press asks to confirm, the second removes.
    kit.down(1);
    kit.app.press("ctrl+d");
    kit.wait_for("Press ctrl+d again to confirm");
    assert_eq!(kit.writes().len(), 2);
    kit.app.press("ctrl+d");
    let writes = kit.wait_writes(3);
    assert_eq!(
        writes,
        [
            write("POST", "/api/credential/cred_home/activate", Value::Null),
            write("PATCH", "/api/credential/cred_home", json!({ "label": "laptop" })),
            write("DELETE", "/api/credential/cred_home", Value::Null),
        ]
    );
}

#[test]
fn removing_the_last_account_disconnects() {
    let mut list = integrations();
    list[0]["connections"] = json!([credential("cred_work", "work", None)]);
    let kit = Kit::with(list, "auto");
    kit.connect();
    kit.app.press("return");
    kit.wait_for("Connected accounts");
    kit.down(1);
    kit.app.press("ctrl+d");
    kit.app.press("ctrl+d");
    kit.wait_for("Disconnected OpenCode Console");
    assert!(!kit.tui.dialogs.is_open());
    assert_eq!(kit.writes(), [write("DELETE", "/api/credential/cred_work", Value::Null)]);
}

#[test]
fn an_identity_sign_in_offers_no_other_account_and_signs_out_everywhere() {
    let mut list = integrations();
    let mut acme = credential("cred_acme", "alice@acme.test", None);
    acme["experimental"] = json!({ "identity": "Acme SSO" });
    list[0]["connections"] = json!([acme]);
    let kit = Kit::with(list, "auto");
    kit.connect();
    kit.app.press("return");
    let shown = kit.wait_for("alice@acme.test");
    assert!(!shown.contains("Add account") && !shown.contains("rename"), "{shown}");
    kit.app.press("ctrl+r");
    kit.app.press("ctrl+d");
    kit.wait_for("Press ctrl+d again to sign out of Acme SSO");
    kit.app.press("ctrl+d");
    kit.wait_for("Signed out of Acme SSO everywhere");
    assert_eq!(kit.writes(), [write("DELETE", "/api/credential/cred_acme", Value::Null)]);
}

#[test]
fn a_row_asks_for_the_sign_in_that_an_integration_listed_under_it_reports() {
    let mut list = integrations();
    list[2]["experimental"] = json!({});
    list[3]["connections"] = json!([credential("cred_ant", "personal", None)]);
    list[4]["experimental"] = json!({ "status": { "status": "needs_auth", "message": "Sign in with Acme SSO" } });
    let kit = Kit::with(list, "auto");
    kit.connect();
    let shown = kit.wait_for("Sign in required →");
    let rows: Vec<&str> = shown.lines().filter(|line| line.contains("Sign in required →")).collect();
    assert!(matches!(rows[..], [row] if row.contains("Anthropic") && !row.contains('✓')), "{shown}");
}

#[test]
fn claude_agent_is_listed_under_anthropic() {
    let mut list = integrations();
    list[4]["methods"] = json!([{ "type": "external", "id": "claude-login", "label": "Claude Agent" }]);
    list[4]["connections"] = json!([credential("cred_claude", "Claude Agent", None)]);
    let kit = Kit::with(list, "auto");
    kit.connect();
    let shown = kit.wait_for("Anthropic");
    assert!(!shown.contains("Claude Agent"), "{shown}");
    // Searching for the plan finds the row it is listed under.
    kit.app.type_text("claude");
    kit.wait_gone("Acme");
    kit.app.press("return");
    // Each integration has its own active account, so both are marked.
    let accounts = kit.wait_for("Connected accounts");
    for label in ["Claude Agent", "personal"] {
        let line = accounts.lines().find(|line| line.contains(label)).unwrap_or_default();
        assert!(line.contains('▪'), "{accounts}");
    }
    kit.app.press("return");
    let methods = kit.wait_for("Connect Anthropic");
    let claude = methods.find("Claude Agent").expect("the Claude Agent sign-in");
    assert!(methods[claude..].contains("API key"), "{methods}");
}

fn claude_credential(id: &str, label: &str, status: Option<Value>) -> Value {
    let mut value = credential(id, label, status);
    value["method"] = json!("external");
    value
}

#[test]
fn claude_agent_setup_shows_errors_and_replaces_credential_when_ready() {
    let kit = Kit::with(
        json!([
            { "id": "anthropic", "name": "Anthropic", "methods": [{ "type": "key", "label": "API key" }], "connections": [] },
            {
                "id": "claude-agent", "name": "Claude Agent",
                "methods": [{ "type": "external", "id": "claude-login", "label": "Claude Agent" }],
                "connections": [],
            },
        ]),
        "auto",
    );
    let connected: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let reopen = || {
        let seen = connected.clone();
        opencode_tui::dialogs::integration::show_auto_connect(
            &kit.tui,
            &IntegrationID("anthropic".into()),
            Some(Rc::new(move |_, id| seen.borrow_mut().push(id))),
        );
    };
    reopen();
    kit.wait_for("Connect Anthropic");
    kit.app.press("return");
    let setup = kit.wait_for("claude auth login");
    assert!(setup.contains("Connect Claude Agent") && setup.contains("connect enter"), "{setup}");
    assert!(setup.contains("copy command c") && !setup.contains("https://"), "{setup}");
    assert!(kit.writes().is_empty() && connected.borrow().is_empty());

    let capture = opencode_tui::features::links::testing::capture();
    kit.app.press("c");
    kit.wait_for("Copied to clipboard");
    assert_eq!(*capture.0.copied.borrow(), ["claude auth login"]);

    let missing = json!({
        "status": "needs_auth",
        "message": "Claude Code is not installed. Install it, then run `claude auth login`.",
        "url": "https://code.claude.com/docs/en/setup",
    });
    kit.integrations.lock().unwrap()[1]["connections"] =
        json!([claude_credential("cred_claude_1", "Work", Some(missing))]);
    kit.app.press("return");
    let failed = kit.wait_for("Claude Code is not installed.");
    assert!(failed.contains("check again enter") && !failed.contains("Connected Claude Agent"), "{failed}");
    assert!(!failed.contains("code.claude.com") && !failed.contains("https://"), "{failed}");
    assert!(connected.borrow().is_empty());

    // Reopening the "Sign in required →" row opens setup instead of the status URL.
    reopen();
    kit.wait_for("Sign in required →");
    kit.down(1);
    kit.wait_for("remove account");
    kit.app.press("return");
    let reopened = kit.wait_for("Claude Code is not installed.");
    assert!(reopened.contains("Connect Claude Agent"), "{reopened}");
    assert!(kit.opened.borrow().is_empty());

    kit.integrations.lock().unwrap()[1]["connections"] = json!([claude_credential("cred_claude_2", "Work", None)]);
    *kit.models.lock().unwrap() = json!([support::model("claude-agent", "haiku", "Claude Haiku")]);
    kit.app.press("return");
    kit.wait_for("Connected Claude Agent as Work");
    assert_eq!(*connected.borrow(), [Some("claude-agent".into())]);
    let path = format!("/api/integration/claude-agent/connect/external?{QUERY}");
    assert_eq!(
        kit.writes(),
        [
            write("POST", &path, json!({ "methodID": "claude-login" })),
            write("POST", &path, json!({ "methodID": "claude-login", "label": "Work" })),
            write("DELETE", "/api/credential/cred_claude_1", Value::Null),
        ]
    );
}

#[test]
fn claude_agent_setup_times_out_and_accepts_a_late_result() {
    let kit = Kit::with(
        json!([{
            "id": "claude-agent", "name": "Claude Agent",
            "methods": [{ "type": "external", "id": "claude-login", "label": "Claude Agent" }],
            "connections": [],
        }]),
        "auto",
    );
    opencode_tui::dialogs::integration::show_auto_connect(&kit.tui, &IntegrationID("claude-agent".into()), None);
    kit.wait_for("claude auth login");

    let mut deprecated = support::model("claude-agent", "old", "Old Claude");
    deprecated["status"] = json!("deprecated");
    kit.integrations.lock().unwrap()[0]["connections"] =
        json!([claude_credential("cred_claude_1", "Claude Agent", None)]);
    *kit.models.lock().unwrap() = json!([deprecated]);
    let providers = kit.reads("/api/provider");
    kit.app.press("return");
    kit.wait_for("Checking Claude Code…");
    kit.wait("initial check catalog synced", || {
        kit.tui.local.integration("claude-agent").is_some_and(|item| !item.connections.is_empty())
            && kit.tui.local.models(|models| models.iter().any(|model| model.id == "old"))
            && kit.reads("/api/provider") > providers
    });
    let timeout = "Couldn't confirm that Claude Code is ready.";
    let timed_out = (0..20).any(|_| {
        kit.app.advance(Duration::from_secs(65));
        kit.app.wait_until(Duration::from_millis(50), || kit.app.text().contains(timeout))
    });
    assert!(timed_out, "{}", kit.app.text());
    assert!(!kit.app.text().contains("Checking Claude Code…"));

    let old = json!({ "status": "needs_auth", "message": "Claude Code is too old." });
    kit.integrations.lock().unwrap()[0]["connections"] =
        json!([claude_credential("cred_claude_1", "Claude Agent", Some(old))]);
    kit.tui.local.load_integrations();
    let late = kit.wait_for("Claude Code is too old.");
    assert!(!late.contains(timeout), "{late}");
}

#[test]
fn connecting_says_who_signed_in_unless_named_after_the_integration() {
    for (label, want) in
        [("alice@acme.test", "Connected Claude Agent as alice@acme.test"), ("Claude Agent", "Connected Claude Agent")]
    {
        let kit = Kit::new();
        opencode_tui::dialogs::integration::show_auto_connect(&kit.tui, &IntegrationID("claude-agent".into()), None);
        kit.wait_for("Connect Claude Agent");
        kit.app.type_text("sk-test");
        kit.integrations.lock().unwrap()[4]["connections"] = json!([credential("cred_new", label, None)]);
        kit.app.press("return");
        let shown = kit.wait_for(want);
        assert_eq!(shown.contains("Connected Claude Agent as"), label != "Claude Agent", "{shown}");
    }
}

#[test]
fn opencode_device_sign_in_sends_tui_client_id_only_when_declared() {
    for (form, want) in [
        (
            json!([
                { "key": "server", "type": "string", "format": "uri", "hidden": true, "default": "https://opencode.ai/console" },
                { "key": "client_id", "type": "string", "hidden": true, "default": "opencode-cli" },
            ]),
            json!({
                "methodID": "device",
                "answer": { "server": "https://opencode.ai/console", "client_id": "opencode-tui" },
            }),
        ),
        (
            json!([
                { "key": "server", "type": "string", "format": "uri", "hidden": true, "default": "https://opencode.ai/console" },
            ]),
            json!({
                "methodID": "device",
                "answer": { "server": "https://opencode.ai/console" },
            }),
        ),
    ] {
        let mut list = integrations();
        list[0]["connections"] = json!([]);
        list[0]["methods"][0]["form"] = form;
        let kit = Kit::with(list.clone(), "auto");
        opencode_tui::dialogs::integration::show_auto_connect(&kit.tui, &IntegrationID("opencode".into()), None);
        kit.wait_for("Waiting for authorization");
        assert_eq!(
            kit.writes(),
            [write("POST", &format!("/api/integration/opencode/connect/oauth?{QUERY}"), want.clone())]
        );

        let upsell = Kit::with(list, "auto");
        opencode_tui::dialogs::go_upsell::show(
            &upsell.tui.local,
            opencode_tui::dialogs::go_upsell::Offer { can_continue: Rc::new(|| true), on_subscribe: Rc::new(|| {}) },
        );
        upsell.app.press("return");
        upsell.wait_for("Waiting for authorization");
        assert_eq!(upsell.writes(), [write("POST", &format!("/api/integration/opencode/connect/oauth?{QUERY}"), want)]);
    }
}

#[test]
fn an_mcp_sign_in_goes_straight_to_its_method() {
    let kit = Kit::new();
    opencode_tui::dialogs::integration::show_auto_connect(&kit.tui, &IntegrationID("mcp_notion".into()), None);
    kit.wait_for("Waiting for authorization");
    assert_eq!(
        kit.writes(),
        [write("POST", &format!("/api/integration/mcp_notion/connect/oauth?{QUERY}"), json!({ "methodID": "mcp" }))]
    );
    kit.app.press("escape");
    kit.connect();
    assert!(!kit.app.text().contains("Notion"));
}

#[test]
fn a_refused_mcp_sign_in_signs_in_again_and_replaces_its_account() {
    let kit = Kit::with(
        json!([{
            "id": "mcp_linear", "name": "linear", "metadata": { "source": "mcp" },
            "methods": [{ "type": "oauth", "id": "mcp", "label": "linear" }],
            "connections": [credential("cred_work", "work", None), credential("cred_home", "home", None)],
        }]),
        "auto",
    );
    kit.tui.keymap.dispatch("mcp.list", None);
    kit.wait_for("Sign in required");
    kit.app.press("return");
    kit.wait_for("Connected accounts");
    // Accounts are sorted by label: home, work. Only "work" is active, so only it is asked to sign in.
    assert_eq!(kit.app.text().matches("Sign in required").count(), 1);
    kit.down(2);
    kit.app.press("return");
    kit.wait_for("Waiting for authorization");
    let connect = write(
        "POST",
        &format!("/api/integration/mcp_linear/connect/oauth?{QUERY}"),
        json!({ "methodID": "mcp", "label": "work" }),
    );
    assert_eq!(kit.writes(), std::slice::from_ref(&connect));
    *kit.status.lock().unwrap() = json!({ "status": "complete", "time": { "created": 1, "expires": 2 } });
    assert!(kit.poll_until(|| kit.writes().len() >= 2), "the old account was never removed: {:?}", kit.writes());
    assert_eq!(kit.writes(), [connect, write("DELETE", "/api/credential/cred_work", Value::Null)]);
    kit.wait_for("MCP servers");
}

#[test]
fn a_command_connect_shows_its_output_and_completes() {
    let mut list = integrations();
    list.as_array_mut().unwrap().push(json!({
        "id": "mcp_cli", "name": "CLI tool", "metadata": { "source": "mcp" },
        "methods": [{ "type": "command", "id": "login", "label": "Log in with the CLI", "command": ["cli", "login"] }],
        "connections": [],
    }));
    let kit = Kit::with(list, "auto");
    *kit.status.lock().unwrap() = json!({
        "status": "pending", "message": "Visit example.test and enter 1234\n",
        "time": { "created": 1, "expires": 2 },
    });
    opencode_tui::dialogs::integration::show_auto_connect(&kit.tui, &IntegrationID("mcp_cli".into()), None);
    kit.wait_for("Visit example.test and enter 1234");
    kit.wait_for("Waiting for command to finish");
    *kit.status.lock().unwrap() = json!({
        "status": "failed", "message": "Login refused", "time": { "created": 1, "expires": 2 },
    });
    assert!(kit.poll_until(|| kit.app.text().contains("Login refused")));
    assert!(!kit.tui.dialogs.is_open());
    assert_eq!(
        kit.writes(),
        [write("POST", &format!("/api/integration/mcp_cli/connect/command?{QUERY}"), json!({ "methodID": "login" }))]
    );
}

#[test]
fn form_steps_open_a_link_take_an_own_answer_and_a_multiselect() {
    let mut list = integrations();
    list.as_array_mut().unwrap().push(json!({
        "id": "mcp_aws", "name": "AWS", "metadata": { "source": "mcp" },
        "methods": [{
            "type": "external", "id": "profile", "label": "AWS profile",
            "form": [
                { "key": "login", "type": "external", "url": "https://aws.example/login", "title": "Sign in to AWS" },
                {
                    "key": "profile", "type": "string", "title": "Profile", "required": true, "custom": true,
                    "options": [{ "value": "default", "label": "default" }],
                },
                {
                    "key": "regions", "type": "multiselect", "title": "Regions", "required": true,
                    "options": [{ "value": "us", "label": "US" }, { "value": "eu", "label": "EU" }],
                },
                // Hidden: its default is sent without a question.
                { "key": "source", "type": "string", "hidden": true, "default": "tui" },
                // Shown only for another profile.
                {
                    "key": "role", "type": "string", "title": "Role",
                    "when": [{ "key": "profile", "op": "eq", "value": "default" }],
                },
            ],
        }],
        "connections": [],
    }));
    let kit = Kit::with(list, "auto");
    opencode_tui::dialogs::integration::show_auto_connect(&kit.tui, &IntegrationID("mcp_aws".into()), None);
    kit.wait_for("Open link");
    assert!(!kit.app.text().contains("I finished"));
    kit.app.press("return");
    kit.wait_for("Open link again");
    assert_eq!(*kit.opened.borrow(), ["https://aws.example/login"]);
    kit.down(1);
    kit.app.press("return");
    // The second choice can be below the viewport because the height counts options but excludes the gaps.
    kit.wait_for("1. default");
    kit.down(1);
    kit.wait_for("2. Type your own answer");
    kit.app.press("return");
    kit.app.type_text("dev");
    kit.app.press("return");
    // The multiselect offers "Continue" once one region is checked.
    kit.wait_for("[ ] US");
    assert!(!kit.app.text().contains("Continue"));
    kit.app.press("return");
    kit.wait_for("[x] US");
    kit.down(2);
    kit.app.press("return");
    kit.wait_for("Connected AWS");
    assert_eq!(
        kit.writes(),
        [write(
            "POST",
            &format!("/api/integration/mcp_aws/connect/external?{QUERY}"),
            json!({
                "methodID": "profile",
                "answer": { "login": true, "profile": "dev", "regions": ["us"], "source": "tui" },
            })
        )]
    );
}

#[test]
fn a_google_ai_plan_sign_in_selects_helium_at_high_instead_of_the_picker() {
    let with_variants = |id: &str, name: &str| {
        let mut model = support::model("google-ai-plan", id, name);
        model["variants"] = json!([{ "id": "low" }, { "id": "high" }]);
        model
    };
    let fake = Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/location") => (200, support::location(DIRECTORY)),
        ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
        ("GET", "/api/integration") => (
            200,
            list(
                DIRECTORY,
                json!([{
                    "id": "google-ai-plan", "name": "Google AI Ultra plan",
                    "methods": [{ "type": "key", "id": "key", "label": "API key" }],
                    "connections": [],
                }]),
            ),
        ),
        ("GET", "/api/provider") => (
            200,
            list(
                DIRECTORY,
                json!([{
                    "id": "google-ai-plan", "name": "Google AI Ultra plan", "integrationID": "google-ai-plan",
                    "activation": "enabled", "package": "google",
                }]),
            ),
        ),
        // Neon first: without the sign-in default, it would be the first choice.
        ("GET", "/api/model") => (
            200,
            list(
                DIRECTORY,
                json!([
                    with_variants("gemini-4-neon", "Gemini 4 Neon"),
                    with_variants("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
                    with_variants("gemini-helium", "Gemini Helium")
                ]),
            ),
        ),
        ("POST", "/api/integration/google-ai-plan/connect/key") => (204, Value::Null),
        _ => support::base(seen, DIRECTORY),
    });
    let home = opencode_util::temp::tempdir().unwrap();
    let deps = Deps {
        directory: DIRECTORY.into(),
        roots: support::roots(support::home_paths(home.path()), "test"),
        route: Route::Home,
        ..support::deps(Arc::new(fake))
    };
    let h = support::mount(100, 34, deps);
    let local = h.tui.local.clone();
    assert!(h.app.wait_until(WAIT, || local.ready() && local.catalog_ready()));
    h.tui.keymap.dispatch("provider.connect", None);
    h.wait_for("Connect an integration");
    h.app.press("return");
    h.wait_for("Submit");
    h.app.type_text("key");
    h.app.press("return");
    h.wait("Helium is selected", || {
        local.current().is_some_and(|model| model.model_id == "gemini-helium") && local.dialogs.is_empty()
    });
    assert_eq!(local.variant().as_deref(), Some("high"));
    assert!(!h.app.text().contains("Search models"), "{}", h.app.text());
}

#[test]
fn connecting_an_integration_lists_every_provider_it_serves() {
    let fake = Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/location") => (200, support::location(DIRECTORY)),
        ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
        ("GET", "/api/integration") => (
            200,
            list(
                DIRECTORY,
                json!([{
                    "id": "opencode", "name": "OpenCode",
                    "methods": [{ "type": "key", "id": "key", "label": "API key" }],
                    "connections": [{ "type": "credential", "id": "cred_1", "label": "Personal", "method": "key" }],
                }]),
            ),
        ),
        ("GET", "/api/provider") => (
            200,
            list(
                DIRECTORY,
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
            list(
                DIRECTORY,
                json!([
                    support::model("opencode", "zen", "Zen Model"),
                    support::model("opencode-go", "go", "Go Model"),
                    support::model("ollama", "local", "Local Model"),
                ]),
            ),
        ),
        ("POST", "/api/integration/opencode/connect/key") => (204, Value::Null),
        _ => support::base(seen, DIRECTORY),
    });
    let home = opencode_util::temp::tempdir().unwrap();
    let deps = Deps {
        directory: DIRECTORY.into(),
        roots: support::roots(support::home_paths(home.path()), "test"),
        route: Route::Home,
        ..support::deps(Arc::new(fake))
    };
    let h = support::mount(100, 34, deps);
    let local = h.tui.local.clone();
    assert!(h.app.wait_until(WAIT, || local.ready() && local.catalog_ready() && local.connected()));
    h.tui.keymap.dispatch("provider.connect", None);
    h.wait_for("Connect an integration");
    h.app.press("return");
    h.wait_for("Connected accounts");
    h.app.press("return");
    h.wait_for("Submit");
    h.app.type_text("sk-test");
    h.app.press("return");
    let screen = h.wait_for("Search models");
    assert!(screen.contains("Zen Model"), "{screen}");
    assert!(screen.contains("Go Model"), "{screen}");
    assert!(!screen.contains("Local Model"), "{screen}");
}
