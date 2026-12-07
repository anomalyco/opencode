//! The `automations` experiment: `/automations` and its read of the server exist only while it is on, and a row's keys
//! act on it.

use std::sync::Arc;

use opencode_tui::dialogs::settings;
use opencode_tui::{Deps, Route};
use serde_json::json;

use crate::support::{self, Fake, Harness, Log, Seen};

const PATH: &str = "/api/experimental/automation";

fn open(config: &str, reply: impl Fn(&Seen) -> Option<support::Reply> + Send + Sync + 'static) -> (Harness, Log) {
    let fake = Fake::new(move |seen| reply(seen).unwrap_or_else(|| support::base(seen, support::DIRECTORY)));
    let log = fake.log();
    let deps =
        Deps { route: Route::Home, config: support::config(support::decode(config)), ..support::deps(Arc::new(fake)) };
    (support::mount(100, 30, deps), log)
}

fn settle(harness: &Harness) {
    for _ in 0..3 {
        harness.app.advance(std::time::Duration::from_millis(1));
        harness.app.render();
    }
}

fn offered(harness: &Harness) -> bool {
    harness.tui.keymap.commands().into_iter().any(|command| command.id == "automations.list" && command.enabled)
}

fn seen(log: &Log, method: &str, path: &str) -> usize {
    log.lock().unwrap().iter().filter(|seen| seen.method == method && seen.path == path).count()
}

fn experiment(harness: &Harness, on: bool) {
    settings::update(&harness.tui, move |config| {
        settings::set_path(config, &["experimental", "automations"], json!(on))
    });
    settle(harness);
}

#[test]
fn only_the_experiment_offers_automations_and_reads_them() {
    let (harness, log) =
        open(r#"{ "animations": false }"#, |seen| (seen.path == PATH).then(|| (200, json!({ "data": [] }))));
    settle(&harness);
    for on in [false, true, false] {
        experiment(&harness, on);
        assert_eq!(offered(&harness), on);
        harness.dispatch("automations.list");
        settle(&harness);
        assert_eq!(harness.tui.dialogs.is_open(), on);
        harness.tui.dialogs.clear();
    }
    harness.wait("the one read", || seen(&log, "GET", PATH) == 1);
    let directory = log.lock().unwrap().iter().find(|seen| seen.path == PATH).map(|seen| seen.param("directory"));
    assert_eq!(directory.as_deref(), Some(support::DIRECTORY));
}

#[test]
fn a_delete_waits_for_a_second_press_and_a_refusal_shows_in_the_list() {
    let row = json!({
        "id": "aut_1", "name": "CI watch", "projectID": "project", "directory": support::DIRECTORY,
        "trigger": { "type": "every", "every": "15 minutes" }, "tz": "UTC",
        "action": { "type": "shell", "command": "true" }, "status": "active", "runCount": 0,
        "time": { "created": 1, "updated": 1 },
    });
    let config = r#"{ "animations": false, "experimental": { "automations": true } }"#;
    let (harness, log) = open(config, move |seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", PATH) => Some((200, json!({ "data": [row.clone()] }))),
        ("POST", "/api/experimental/automation/aut_1/run") => {
            Some((400, json!({ "_tag": "BadRequest", "message": "Run refused: still running" })))
        }
        ("DELETE", "/api/experimental/automation/aut_1") => Some((204, json!(null))),
        _ => None,
    });
    settle(&harness);
    harness.dispatch("automations.list");
    let screen = harness.wait_for("CI watch");
    assert!(screen.contains("pause") && !screen.contains("resume"), "{screen}");
    harness.app.press("ctrl+r");
    harness.wait_for("Run refused: still running");
    harness.wait("the read after the run", || seen(&log, "GET", PATH) == 2);
    let delete = "/api/experimental/automation/aut_1";
    harness.app.press("ctrl+d");
    harness.wait_for("Press ctrl+d again to confirm");
    settle(&harness);
    assert_eq!(seen(&log, "DELETE", delete), 0);
    assert!(!harness.app.text().contains("Run refused"), "the next action clears the refusal");
    harness.app.press("ctrl+d");
    harness
        .wait("one delete and a read after it", || seen(&log, "DELETE", delete) == 1 && seen(&log, "GET", PATH) == 3);
}

#[test]
fn a_typed_search_never_acts_on_the_highlighted_row() {
    let row = json!({
        "id": "aut_1", "name": "Nightly backup", "projectID": "project", "directory": support::DIRECTORY,
        "trigger": { "type": "every", "every": "1 hour" }, "tz": "UTC",
        "action": { "type": "shell", "command": "true" }, "status": "active", "runCount": 0,
        "time": { "created": 1, "updated": 1 },
    });
    let config = r#"{ "animations": false, "experimental": { "automations": true } }"#;
    let (harness, log) = open(config, move |seen| (seen.path == PATH).then(|| (200, json!({ "data": [row.clone()] }))));
    settle(&harness);
    harness.dispatch("automations.list");
    harness.wait_for("Nightly backup");
    let mut rng = opencode_util::rng::SplitMix64(41);
    let words = ["nightly", "backup", "a", "run", "x", "every hour"];
    for _ in 0..20 {
        let query = (0..rng.below(3) + 1).map(|_| words[rng.below(6) as usize]).collect::<Vec<_>>().join(" ");
        harness.app.type_text(&query);
        settle(&harness);
        assert!(harness.app.text().contains(&query), "{query:?} did not reach the search");
        for _ in 0..query.chars().count() {
            harness.app.press("backspace");
        }
    }
    let acted = log.lock().unwrap().iter().filter(|seen| seen.method != "GET").count();
    assert_eq!(acted, 0, "a typed key acted on the row");
}
