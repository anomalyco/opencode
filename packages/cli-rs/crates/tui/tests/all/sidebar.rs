//! MCP sidebar actions and persisted section state.

use crate::support::{self, DIRECTORY, Fake, deref_harness, list};

use std::sync::Arc;
use std::time::Duration;

use opencode_plugin::{Host, SlotInput, slot};
use opencode_tui::{Deps, Route};
use opentui::prelude::*;
use serde_json::{Value, json};

/// Three servers, so the list folds; `linear` failed.
fn servers() -> Value {
    json!([
        { "name": "linear", "status": { "status": "failed", "error": "MCP error -32000: Connection closed" } },
        { "name": "github", "status": { "status": "connected" } },
        { "name": "sentry", "status": { "status": "needs_auth", "error": "Authentication required" } },
    ])
}

struct Sidebar {
    harness: support::Harness,
    _home: Option<opencode_util::temp::TempDir>,
}

deref_harness!(Sidebar);

fn mount(plugins: &[&str], stored: bool) -> Sidebar {
    let fake = Fake::new(|seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/mcp") => (200, list(DIRECTORY, servers())),
        _ => support::base(seen, DIRECTORY),
    });
    let home = stored.then(|| opencode_util::temp::tempdir().unwrap());
    let config = json!({ "animations": false, "plugins": plugins });
    let deps = Deps {
        config: support::config(support::decode(&config.to_string())),
        roots: home.as_ref().and_then(|home| support::roots(support::home_paths(home.path()), "test")),
        ..support::deps(Arc::new(fake))
    };
    let harness = support::mount(170, 30, deps);
    let sidebar = Sidebar { harness, _home: home };
    sidebar.wait_for("Getting started");
    sidebar
}

impl Sidebar {
    /// Waits for the MCP list, and dismisses the toast its sign-in server shows over the sidebar.
    fn servers(&self) {
        self.wait_for("sentry");
        self.wait_for("MCP server needs authentication");
        self.tui.toasts.dismiss();
        self.wait_gone("MCP server needs authentication");
    }

    fn click(&self, text: &str) {
        let screen = self.app.text();
        let (x, y) = screen
            .lines()
            .enumerate()
            .filter_map(|(y, line)| Some((line[..line.rfind(text)?].chars().count() as u16, y as u16)))
            .find(|(x, _)| *x > 120)
            .unwrap_or_else(|| panic!("no {text:?} in the sidebar:\n{screen}"));
        self.app.click(x, y);
    }
}

#[test]
fn a_failed_mcp_row_opens_its_error() {
    let h = mount(&[], false);
    h.servers();
    h.click("linear");
    let screen = h.wait_for("MCP server: linear");
    assert!(screen.contains("MCP error -32000: Connection closed"), "{screen}");
}

#[test]
fn a_fold_survives_a_remount() {
    let h = mount(&[], false);
    h.servers();
    h.click("MCP");
    h.wait_for("MCP (1 active, 2 errors)");
    assert!(!h.app.text().contains("sentry"), "{}", h.app.text());
    h.tui.navigate(Route::Home);
    h.wait_gone("MCP (1 active");
    h.tui.navigate(support::session_route("ses_a"));
    h.wait_for("MCP (1 active, 2 errors)");
    h.click("MCP");
    h.wait_for("sentry");
}

#[test]
fn a_theme_switch_restyles_the_sidebar_in_place() {
    support::assert_restyles_in_place(
        || mount(&[], false),
        |h| {
            h.servers();
            h.click("MCP");
        },
        |screen| screen.contains("MCP (1 active, 2 errors)"),
    );
}

#[test]
fn dismissing_the_card_stores_the_new_value() {
    let h = mount(&[], true);
    h.click("✕");
    h.wait_gone("Getting started");
    let key = "plugin.opencode.sidebar.footer.getting-started";
    let stored: Value = serde_json::from_str(&h.tui.storage_read(key).unwrap()).unwrap();
    assert_eq!(stored, json!({ "dismissed": true }));
    let storage = h.tui.storage().unwrap();
    let written = h.app.wait_until(support::WAIT, || storage.load(key, &Value::Null).ok() == Some(stored.clone()));
    assert!(written, "{:?}", storage.load(key, &Value::Null));
}

const VIEW: &str = "plugin.opencode.sidebar.mcp.view";
const CARD: &str = "plugin.opencode.sidebar.footer.getting-started";

impl Sidebar {
    fn write(&self, key: &str, value: Value) {
        let file = self.tui.storage().unwrap().file(key).unwrap();
        opencode_local::storage::write_json_atomic(&file, &value).unwrap();
    }

    /// Waits until `key` holds `value` on disk.
    #[track_caller]
    fn on_disk(&self, key: &str, value: Value) {
        let storage = self.tui.storage().unwrap();
        let written =
            self.app.wait_until(support::WAIT, || storage.load(key, &Value::Null).ok() == Some(value.clone()));
        assert!(written, "{key}: {:?}", storage.load(key, &Value::Null));
    }
}

#[test]
fn a_fold_keeps_the_other_fields_of_the_view() {
    let h = mount(&[], true);
    h.write(VIEW, json!({ "open": true, "sibling": 1 }));
    h.servers();
    h.click("MCP");
    h.wait_for("MCP (1 active, 2 errors)");
    h.on_disk(VIEW, json!({ "open": false, "sibling": 1 }));
}

#[test]
fn the_sections_take_in_another_clients_writes() {
    let h = mount(&[], true);
    h.servers();
    h.write(VIEW, json!({ "open": false, "other": 2 }));
    h.wait_for("MCP (1 active, 2 errors)");
    h.click("MCP");
    h.wait_for("sentry");
    h.on_disk(VIEW, json!({ "open": true, "other": 2 }));
    h.write(CARD, json!({ "seen": 3 }));
    h.app.wait_until(std::time::Duration::from_millis(300), || false);
    h.click("✕");
    h.wait_gone("Getting started");
    h.on_disk(CARD, json!({ "seen": 3, "dismissed": true }));
}

#[test]
fn quick_writes_land_in_order() {
    let h = mount(&[], true);
    for count in 0..40 {
        h.tui.storage_write("plugin.test.count", &json!({ "count": count }).to_string()).unwrap();
    }
    h.on_disk("plugin.test.count", json!({ "count": 39 }));
    h.app.wait_until(std::time::Duration::from_millis(200), || false);
    h.on_disk("plugin.test.count", json!({ "count": 39 }));
}

#[test]
fn a_restored_key_reads_and_lands_as_before() {
    let h = mount(&[], true);
    let key = "plugin.test.count";
    for count in [1, 2] {
        h.tui.storage_write(key, &json!({ "count": count }).to_string()).unwrap();
    }
    h.tui.storage_restore(key, Some(&json!({ "count": 1 }).to_string()));
    assert_eq!(h.tui.storage_read(key), Some(json!({ "count": 1 }).to_string()));
    h.on_disk(key, json!({ "count": 1 }));
    h.tui.storage_restore(key, None);
    assert_eq!(h.tui.storage_read(key), None);
    h.on_disk(key, Value::Null);
}

#[test]
fn the_sections_let_go_of_their_settings_listeners() {
    let h = mount(&[], false);
    let input = SlotInput { session_id: Some("ses_a".to_owned()), ..SlotInput::default() };
    let mounts = |count: usize| {
        for _ in 0..count {
            let parent = View::new(&h.app);
            let content = opencode_tui::plugins::host::slot(&h.tui, &parent, slot::SIDEBAR_CONTENT, &input);
            let footer = opencode_tui::plugins::host::slot(&h.tui, &parent, slot::SIDEBAR_FOOTER, &input);
            assert!(!content.is_empty() && !footer.is_empty());
        }
        h.app.render();
        h.tui.settings.listener_count()
    };
    let before = mounts(0);
    assert_eq!(mounts(50), before);
}

#[test]
fn a_hidden_sidebar_mounts_no_section() {
    let h = support::mount(
        100,
        30,
        Deps {
            config: support::config(support::decode(r#"{ "animations": false }"#)),
            ..support::deps(Arc::new(Fake::new(|seen| support::base(seen, DIRECTORY))))
        },
    );
    h.wait_for("Fix the parser");
    let hidden = h.tui.settings.listener_count();
    h.tui.keymap.dispatch("session.sidebar.toggle", None);
    h.wait_for("Getting started");
    assert!(h.tui.settings.listener_count() >= hidden + 5, "{hidden} -> {}", h.tui.settings.listener_count());
    h.tui.keymap.dispatch("session.sidebar.toggle", None);
    h.wait_gone("Getting started");
    h.app.wait_until(std::time::Duration::from_millis(100), || false);
    assert_eq!(h.tui.settings.listener_count(), hidden);
    // Closing the narrow overlay leaves the saved `auto` preference intact when the terminal widens.
    h.app.resize(170, 30);
    h.wait_for("Getting started");
}

#[test]
fn hides_onboarding_for_a_connected_integration_or_configured_provider() {
    let render = |integrations: Value, providers: Value, models: Value| {
        let fake = Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
            ("GET", "/api/integration") => (200, list(DIRECTORY, integrations.clone())),
            ("GET", "/api/provider") => (200, list(DIRECTORY, providers.clone())),
            ("GET", "/api/model") => (200, list(DIRECTORY, models.clone())),
            _ => support::base(seen, DIRECTORY),
        });
        let deps = Deps {
            config: support::config(support::decode(r#"{ "animations": false }"#)),
            ..support::deps(Arc::new(fake))
        };
        let h = support::mount_still(170, 30, deps);
        h.wait_for("Fix the parser");
        h.wait("catalogs loaded", || {
            h.tui.data.read(|state| {
                state
                    .location(None)
                    .is_some_and(|loc| loc.integration.is_some() && loc.provider.is_some() && loc.model.is_some())
            })
        });
        h.wait("views synced", || h.tui.synced());
        h.app.render().text()
    };
    let connected = render(
        json!([{
            "id": "anthropic", "name": "Anthropic", "methods": [],
            "connections": [{ "type": "env", "name": "ANTHROPIC_API_KEY" }],
        }]),
        json!([]),
        json!([]),
    );
    let configured = render(
        json!([]),
        json!([{ "id": "ollama", "name": "Ollama", "activation": "enabled", "package": "openai-compatible" }]),
        json!([support::model("ollama", "local", "Local Model")]),
    );
    let keyless = render(
        json!([]),
        json!([{ "id": "opencode", "name": "OpenCode", "activation": "auto", "package": "opencode" }]),
        json!([support::model("opencode", "free", "Free Model")]),
    );
    assert!(!connected.contains("Getting started"), "{connected}");
    assert!(!configured.contains("Getting started"), "{configured}");
    assert!(keyless.contains("Getting started"), "{keyless}");
}

// The toggle keeps the sidebar's shown state in `layout`; a later change of `session.sidebar` must still win.
#[test]
fn the_last_toggle_or_sidebar_setting_wins() {
    use opencode_tui::dialogs::settings;
    let config = json!({ "animations": false });
    let deps = Deps {
        config: support::config(support::decode(&config.to_string())),
        ..support::deps(Arc::new(Fake::new(|seen| support::base(seen, DIRECTORY))))
    };
    let h = support::mount(170, 30, deps);
    h.wait_for("Getting started");
    let (mut expected, mut configured, mut seed) = (true, "auto", 0x2545_f491_u32);
    for step in 0..200 {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let action = if seed >> 16 & 1 == 0 {
            h.dispatch("session.sidebar.toggle");
            expected = !expected;
            "toggle"
        } else {
            configured = if configured == "auto" { "hide" } else { "auto" };
            settings::update(&h.tui, move |draft| {
                settings::set_path(draft, &["session", "sidebar"], json!(configured))
            });
            // Wide enough to dock, `auto` shows it.
            expected = configured == "auto";
            configured
        };
        h.app.render();
        let shown = h.app.text().contains("Getting started");
        assert_eq!(shown, expected, "step {step}, after {action}:\n{}", h.app.text());
    }
}

// For any moves, wheel steps, focus changes and pauses, the hidden sidebar's bar shows exactly while the terminal has
// the focus and the pointer was last seen on it, less than a second ago.
#[test]
fn an_edge_bar_shows_only_under_a_pointer_that_is_still_there() {
    let config = json!({ "animations": false });
    let deps = Deps {
        config: support::config(support::decode(&config.to_string())),
        ..support::deps(Arc::new(Fake::new(|seen| support::base(seen, DIRECTORY))))
    };
    let h = support::mount(100, 30, deps);
    h.wait_for("ctrl+p commands");
    let (mut focused, mut rested, mut seed) = (true, None::<u64>, 0x2545_f491_u32);
    for step in 0..400 {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let (action, pick) = (seed >> 16 & 3, seed >> 20);
        match action {
            0 | 1 => {
                let x = [99, 98, 60][pick as usize % 3];
                let y = 5 + (pick % 10) as u16;
                if action == 0 {
                    h.app.hover(x, y)
                } else {
                    h.app.scroll(x, y, true)
                }
                // A wheel step moves the hover once its frame is out.
                h.app.render();
                rested = (focused && x >= 98).then_some(0);
            }
            2 => {
                let pause = u64::from(pick % 12) * 100;
                h.app.advance(Duration::from_millis(pause));
                rested = rested.map(|rested| rested + pause);
            }
            _ => {
                focused = pick % 2 == 0;
                h.app.dispatch(opentui::input::Event::Focus(focused));
                rested = None;
            }
        }
        let frame = h.app.render();
        let bg = |x| frame.cell(x, 4).map(|cell| cell.bg);
        let shown = bg(99) != bg(98);
        assert_eq!(shown, rested.is_some_and(|rested| rested < 1000), "step {step}, action {action}");
    }
}
