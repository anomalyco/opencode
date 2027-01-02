//! Go upsell checkout waiting, polling backoff, error retry, and tagged Console links.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_local::model_pref::Model;
use opencode_tui::dialogs::go_upsell::{self, GO_UPSELL_URL, GO_URL, Offer};
use opencode_tui::features::links;
use opencode_tui::{Deps, Route};
use serde_json::json;

use crate::support::{self, Harness, WAIT};

const DIR: &str = "/tmp/opencode/app";

#[derive(Default)]
struct State {
    connected: bool,
    device: bool,
    go: bool,
    unlisted: bool,
    fail_connect: bool,
    order: Vec<&'static str>,
}

fn mount(initial: State) -> (Harness, Arc<Mutex<State>>, Rc<Cell<usize>>, opencode_util::temp::TempDir) {
    let state = Arc::new(Mutex::new(initial));
    let shared = state.clone();
    let fake = support::Fake::new(move |seen| {
        let mut s = shared.lock().unwrap();
        let ok = |data| (200, support::list(DIR, data));
        match (seen.method.as_str(), seen.path.as_str()) {
            ("GET", "/api/session") => (200, json!({ "data": [], "cursor": {} })),
            ("GET", "/api/experimental/usage/limits") => {
                s.order.push("usage");
                let meter = json!({ "limited": false, "percent": 3, "resetsAt": 1_700_000_060_000.0 });
                ok(if s.go {
                    json!({
                        "workspace": { "id": "wrk_1", "name": "Personal", "usageURL": "https://example.test/usage" },
                        "budgets": [],
                        "go": { "rolling": meter, "weekly": meter, "monthly": meter },
                    })
                } else {
                    json!(null)
                })
            }
            ("GET", "/api/integration") => {
                let mut methods = vec![json!({ "type": "key", "label": "API key" })];
                if s.device {
                    methods.insert(0, json!({ "id": "device", "type": "oauth", "label": "OpenCode Console account" }));
                }
                let conns = if s.connected {
                    json!([{ "type": "credential", "method": "oauth", "id": "cred_1", "label": "Personal" }])
                } else {
                    json!([])
                };
                ok(json!([{ "id": "opencode", "name": "OpenCode Console", "methods": methods, "connections": conns }]))
            }
            ("GET", "/api/provider") => {
                let p = |id, name| json!({ "id": id, "name": name, "activation": "enabled", "package": "opencode" });
                let mut list = vec![p("opencode", "OpenCode Zen")];
                if s.go {
                    list.push(p("opencode-go", "OpenCode Go"));
                }
                ok(json!(list))
            }
            ("GET", "/api/model") => {
                s.order.push("model");
                let mut list = vec![support::model("opencode", "big-pickle", "Big Pickle")];
                if s.go && !s.unlisted {
                    list.insert(0, support::model("opencode-go", "glm-5-go", "GLM-5 Go"));
                }
                ok(json!(list))
            }
            ("POST", "/api/integration/opencode/connect/oauth") if s.fail_connect => {
                (503, json!({ "message": "Service unavailable" }))
            }
            ("POST", "/api/integration/opencode/connect/oauth") => ok(json!({
                "attemptID": "att_retry", "mode": "auto", "time": { "created": 1, "expires": 2 },
                "url": "https://opencode.ai/console/device?user_code=RTRY-9999", "instructions": "Enter code: RTRY-9999",
            })),
            ("GET", "/api/integration/opencode/connect/oauth/att_retry") => {
                ok(json!({ "status": "pending", "time": { "created": 1, "expires": 2 } }))
            }
            ("DELETE", "/api/integration/opencode/connect/oauth/att_retry") => (204, json!(null)),
            _ => support::base(seen, DIR),
        }
    });
    let home = opencode_util::temp::tempdir().unwrap();
    let deps = Deps {
        directory: DIR.into(),
        roots: support::roots(support::home_paths(home.path()), "test"),
        route: Route::Home,
        ..support::deps(Arc::new(fake))
    };
    let h = support::mount(100, 34, deps);
    let local = &h.tui.local;
    assert!(h.app.wait_until(WAIT, || local.ready() && local.catalog_ready() && local.integrations().is_some()));
    let subscribed = Rc::new(Cell::new(0));
    let count = subscribed.clone();
    let on_subscribe = Rc::new(move || count.set(count.get() + 1));
    go_upsell::show(local, Offer { can_continue: Rc::new(|| true), on_subscribe });
    h.wait_for("Free limit reached");
    (h, state, subscribed, home)
}

#[test]
fn waits_for_go_refreshes_usage_first_and_tags_links() {
    let capture = links::testing::capture();
    let (h, state, subscribed, _home) = mount(State { connected: true, device: true, ..State::default() });
    let (x, y) = h.find(GO_URL);
    assert_eq!(links::link_at(h.app.app(), x, y).as_deref(), Some(GO_UPSELL_URL));
    assert!(!h.app.text().contains("utm_source"));

    state.lock().unwrap().order.clear();
    h.app.press("return");
    let waiting = h.wait_for("Waiting for OpenCode Go");
    assert!(waiting.contains(GO_URL) && !waiting.contains("utm_source"), "{waiting}");
    assert!(waiting.contains("check again r") && waiting.contains("open link enter"), "{waiting}");
    let order = state.lock().unwrap().order.clone();
    let pos = |name| order.iter().position(|&item| item == name).unwrap();
    assert!(pos("usage") < pos("model"), "{order:?}");

    h.app.press("r");
    h.wait_for("No active Go subscription found yet");
    h.app.press("return");
    assert_eq!(*capture.0.opened.borrow(), [GO_UPSELL_URL, GO_UPSELL_URL]);

    state.lock().unwrap().go = true;
    h.app.press("r");
    assert!(h.app.wait_until(WAIT, || subscribed.get() == 1));
    assert!(!h.tui.dialogs.is_open());
    assert_eq!(h.tui.local.current(), Some(Model::new("opencode-go", "glm-5-go")));
}

#[test]
fn backs_off_polling_pauses_after_ten_minutes_and_restarts_on_r() {
    let _capture = links::testing::capture();
    let (h, state, _, _home) = mount(State { connected: true, device: true, ..State::default() });
    let polls = || state.lock().unwrap().order.iter().filter(|&&item| item == "usage").count();
    let quiet = |secs| {
        h.app.advance(Duration::from_secs(secs));
        assert!(!h.app.text().contains("Checking subscription"), "{}", h.app.text());
    };
    // Hold the fake server across multi-interval jumps so `TestApp::advance` cannot drain a finished poll on an
    // unrelated timer tick (such as devtools' 2s sampler) and re-arm extra polls before the jump ends.
    let jump = |secs| {
        let _hold = state.lock().unwrap();
        h.app.advance(Duration::from_secs(secs));
    };
    h.app.press("return");
    h.wait_for("Waiting for OpenCode Go");
    let start = polls();

    quiet(4);
    h.app.advance(Duration::from_secs(1));
    assert!(h.app.wait_until(WAIT, || polls() == start + 1 && h.app.text().contains("Checking automatically")));

    jump(120);
    assert!(h.app.wait_until(WAIT, || polls() == start + 2 && h.app.text().contains("Checking automatically")));
    quiet(10);
    h.app.advance(Duration::from_secs(5));
    assert!(h.app.wait_until(WAIT, || polls() == start + 3 && h.app.text().contains("Checking automatically")));

    jump(8 * 60);
    h.wait_for("Automatic checks paused. Press r to check again.");
    let paused = polls();
    quiet(30);
    assert_eq!(polls(), paused);

    h.app.press("r");
    h.wait_for("No active Go subscription found yet");
    let resumed = polls();
    h.app.advance(Duration::from_secs(5));
    assert!(h.app.wait_until(WAIT, || polls() == resumed + 1 && h.app.text().contains("No active Go subscription")));

    h.app.press("escape");
    assert!(!h.tui.dialogs.is_open());
    h.app.advance(Duration::from_secs(10));
    assert_eq!(polls(), resumed + 1);
}

#[test]
fn shows_error_and_retries_when_device_method_missing_or_connect_fails() {
    let _capture = links::testing::capture();
    let (h, state, _, _home) = mount(State { fail_connect: true, ..State::default() });
    h.app.press("return");
    let missing = h.wait_for("device sign-in is unavailable");
    assert!(missing.contains("retry r") && !missing.contains("Starting authorization…"), "{missing}");

    state.lock().unwrap().device = true;
    h.app.press("r");
    let failed = h.wait_for("503");
    assert!(failed.contains("retry r"), "{failed}");

    state.lock().unwrap().fail_connect = false;
    h.app.press("r");
    let auth = h.wait_for("RTRY-9999");
    assert!(auth.contains("copy code c") && auth.contains("open link enter"), "{auth}");
}

#[test]
fn offers_model_picker_when_go_is_active_without_an_eligible_model() {
    let capture = links::testing::capture();
    let (h, state, subscribed, _home) =
        mount(State { connected: true, device: true, unlisted: true, ..State::default() });
    h.app.press("return");
    h.wait_for("Waiting for OpenCode Go");
    state.lock().unwrap().go = true;
    h.app.press("r");
    let frame = h.wait_for("OpenCode Go is active");
    assert!(frame.contains("No Go model") && frame.contains("browse models enter"), "{frame}");
    assert!(!frame.contains(GO_URL) && !frame.contains("No active Go subscription"), "{frame}");
    h.app.press("return");
    let picker = h.wait_for("Search models");
    assert!(picker.contains("Big Pickle"), "{picker}");
    assert_eq!(*capture.0.opened.borrow(), [GO_UPSELL_URL]);
    assert_eq!(subscribed.get(), 0);
}
