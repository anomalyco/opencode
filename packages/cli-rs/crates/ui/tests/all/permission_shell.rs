use opencode_parity::{Fixture, compare, fixtures_dir};
use opencode_tui_ui::code;
use opencode_tui_ui::theme::{Catalog, ThemeMode};
use opentui::prelude::*;
use opentui::testing::TestApp;

const CORPUS: &str = include_str!("../../../../parity/fixtures/U.4d/corpus.json");

/// `opencode_tui_ui::code::command` equals the TS `ShellCommand` (a muted `$` and `<code filetype="bash">`) cell for
/// cell: each command of the corpus at the fixture width, and the wrapping one again at a narrow width so the
/// row's shrink behavior is compared, as parity/component/U.4d-permission-shell.tsx renders it.
#[test]
fn permission_shell_command_matches_typescript() {
    let corpus: serde_json::Map<String, serde_json::Value> = serde_json::from_str(CORPUS).unwrap();
    let theme = Catalog::default().load("opencode", ThemeMode::Dark).unwrap().theme;
    let syntax = code::command_row_syntax_theme(&theme);
    let mut failed = Vec::new();
    for (key, width, fixture) in [
        ("short", 60u16, "U.4d/short"),
        ("wrap", 60, "U.4d/wrap"),
        ("heredoc", 60, "U.4d/heredoc"),
        ("wrap", 30, "U.4d/wrap-narrow"),
    ] {
        let command = corpus[key].as_str().unwrap();
        let options = AppOptions {
            theme: opentui::theme::Theme {
                background: theme.background.base,
                foreground: Color::WHITE,
                ..opentui::theme::Theme::default()
            },
            light_theme: None,
            ..AppOptions::default()
        };
        let app = TestApp::with_options(width, 12, options);
        let view = code::command(&app, &syntax, theme.text.muted, theme.text.base, command);
        app.root().add(&view);
        let expected = Fixture::load(fixtures_dir().join(format!("{fixture}.json"))).unwrap();
        let actual = Fixture::from_capture(&app.render());
        let comparison = compare(&expected, &actual);
        if !comparison.is_equal() {
            let path = std::env::temp_dir().join("opencode-parity").join(format!("{fixture}.json"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, actual.to_json()).unwrap();
            failed.push(format!("{fixture}: {comparison} ({})", path.display()));
        }
    }
    assert!(failed.is_empty(), "P-COMP:\n{}", failed.join("\n"));
}
