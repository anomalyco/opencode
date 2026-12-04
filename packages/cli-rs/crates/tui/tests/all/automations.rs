//! The `automations` experiment: `/automations` and its read of the server exist only while it is on.

use std::sync::Arc;

use opencode_tui::dialogs::settings;
use opencode_tui::{Deps, Route};
use serde_json::json;

use crate::support::{self, Fake, Harness, Log};

const PATH: &str = "/api/experimental/automation";

fn open(reply: impl Fn() -> support::Reply + Send + Sync + 'static) -> (Harness, Log) {
    let fake = Fake::new(move |seen| match seen.path.as_str() {
        PATH => reply(),
        _ => support::base(seen, support::DIRECTORY),
    });
    let log = fake.log();
    let deps = Deps {
        route: Route::Home,
        config: support::config(support::decode(r#"{ "animations": false }"#)),
        ..support::deps(Arc::new(fake))
    };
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

fn reads(log: &Log) -> Vec<String> {
    log.lock().unwrap().iter().filter(|seen| seen.path == PATH).map(|seen| seen.param("directory")).collect()
}

fn experiment(harness: &Harness, on: bool) {
    settings::update(&harness.tui, move |config| {
        settings::set_path(config, &["experimental", "automations"], json!(on))
    });
    settle(harness);
}

#[test]
fn only_the_experiment_offers_automations_and_reads_them() {
    let (harness, log) = open(|| (200, json!({ "data": [] })));
    settle(&harness);
    for on in [false, true, false] {
        experiment(&harness, on);
        assert_eq!(offered(&harness), on);
        harness.dispatch("automations.list");
        settle(&harness);
        assert_eq!(harness.tui.dialogs.is_open(), on);
        harness.tui.dialogs.clear();
    }
    harness.wait("the one read", || !reads(&log).is_empty());
    assert_eq!(reads(&log), [support::DIRECTORY]);
}
