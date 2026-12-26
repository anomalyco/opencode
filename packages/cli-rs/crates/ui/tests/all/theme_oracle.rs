use indexmap::IndexMap;
use opencode_tui_ui::theme::{Catalog, TerminalColors, Theme, ThemeMode, generate_system, terminal_mode};
use opentui::style::Color;
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../../parity/fixtures/U.1/tokens.json");
const ASSETS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tui/src/theme/assets");

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).unwrap()
}

fn pack(color: Color) -> String {
    format!("{:02x}{:02x}{:02x}{:02x}", color.r, color.g, color.b, color.a)
}

fn unpack(packed: &str) -> Vec<&str> {
    (0..packed.len() / 8).map(|index| &packed[index * 8..index * 8 + 8]).collect()
}

fn mode(name: &str) -> ThemeMode {
    if name == "light" { ThemeMode::Light } else { ThemeMode::Dark }
}

fn mode_name(mode: ThemeMode) -> &'static str {
    if mode == ThemeMode::Light { "light" } else { "dark" }
}

/// Every difference between a Rust view and its TypeScript entry, named by path. Mini's entries leave the surfaces
/// and the shifts out.
fn compare(key: &str, modes: &[ThemeMode], theme: &Theme, expected: &Value, paths: &[String]) -> Vec<String> {
    let mut failures = Vec::new();
    let modes: Vec<_> = modes.iter().map(|mode| mode_name(*mode)).collect();
    let expected_modes: Vec<_> = expected["modes"].as_array().unwrap().iter().map(|m| m.as_str().unwrap()).collect();
    if modes != expected_modes {
        failures.push(format!("{key}: modes {modes:?}, expected {expected_modes:?}"));
    }
    let hues: Vec<_> = theme.hues().iter().map(|(name, _)| name.as_str()).collect();
    let expected_hues: Vec<_> = expected["hues"].as_array().unwrap().iter().map(|h| h.as_str().unwrap()).collect();
    if hues != expected_hues {
        failures.push(format!("{key}: hues {hues:?}, expected {expected_hues:?}"));
    }
    let mut check = |what: &str, names: Vec<String>, actual: Vec<Color>| {
        let Some(wanted) = expected[what].as_str().map(unpack) else { return };
        if wanted.len() != actual.len() {
            failures.push(format!("{key}: {what} has {} colors, expected {}", actual.len(), wanted.len()));
            return;
        }
        for ((name, actual), wanted) in names.iter().zip(actual).zip(wanted) {
            if pack(actual) != wanted {
                failures.push(format!("{key}: {what} {name} is {}, expected {wanted}", pack(actual)));
            }
        }
    };
    let steps = |name: &str| (1..=9).map(|step| format!("{name}.{}", step * 100)).collect::<Vec<_>>();
    let hue_names = theme.hues().iter().flat_map(|(name, _)| steps(name)).collect();
    check("hue", hue_names, theme.hues().iter().flat_map(|(_, scale)| scale.0).collect());
    let categorical = (0..theme.categorical().len()).flat_map(|index| steps(&index.to_string())).collect();
    check("categorical", categorical, theme.categorical().iter().flat_map(|scale| scale.0).collect());
    let sorted = |view: &Theme| {
        let list: IndexMap<String, Color> = view.list().into_iter().collect();
        paths.iter().map(|path| list.get(path).copied().unwrap_or(Color::rgba(1, 2, 3, 4))).collect::<Vec<_>>()
    };
    check("base", paths.to_vec(), sorted(theme));
    check("dialog", paths.to_vec(), sorted(&theme.surface(opencode_tui_ui::theme::Surface::Dialog)));
    check("footer", paths.to_vec(), sorted(&theme.surface(opencode_tui_ui::theme::Surface::DialogFooter)));
    // Shifts take references into the theme, as TypeScript matches colors by identity.
    let token = |path: &String| theme.get(path).unwrap_or(&Color::TRANSPARENT);
    check("decrease", paths.to_vec(), paths.iter().map(|path| theme.decrease(token(path), 1)).collect());
    check("increase", paths.to_vec(), paths.iter().map(|path| theme.decrease(token(path), -2)).collect());
    failures
}

fn paths(fixture: &Value) -> Vec<String> {
    fixture["paths"].as_array().unwrap().iter().map(|path| path.as_str().unwrap().to_owned()).collect()
}

fn report(failures: Vec<String>, checked: usize) {
    assert!(checked > 0, "nothing checked");
    let shown: Vec<_> = failures.iter().take(40).cloned().collect();
    assert!(failures.is_empty(), "{} mismatches over {checked} views:\n{}", failures.len(), shown.join("\n"));
}

#[test]
fn builtin_themes_match_the_typescript_resolver() {
    let fixture = fixture();
    let paths = paths(&fixture);
    let catalog = Catalog::default();
    let mut failures = Vec::new();
    let builtins = fixture["builtins"].as_object().unwrap();
    for (key, expected) in builtins {
        let [name, requested] = key.splitn(2, '/').collect::<Vec<_>>()[..] else { panic!("{key}") };
        let loaded = catalog.load(name, mode(requested)).unwrap();
        assert_eq!(mode_name(loaded.mode), requested, "{key}");
        failures.extend(compare(key, &loaded.modes, &loaded.theme, expected, &paths));
    }
    report(failures, builtins.len());
}

/// A copy of a token shifts like the token, or, when tokens of its value shift differently, stays unchanged; never a
/// wrong step. TypeScript passes the token object itself; a Rust caller often copies the `Color` first
/// (`let raised = theme.background.raised.base`), and the raised background always shifts.
#[test]
fn copied_tokens_shift_like_the_typescript_tokens() {
    let fixture = fixture();
    let paths = paths(&fixture);
    let catalog = Catalog::default();
    let mut failures = Vec::new();
    let builtins = fixture["builtins"].as_object().unwrap();
    for (key, expected) in builtins {
        let [name, requested] = key.splitn(2, '/').collect::<Vec<_>>()[..] else { panic!("{key}") };
        let theme = catalog.load(name, mode(requested)).unwrap().theme;
        for what in ["decrease", "increase"] {
            let wanted = unpack(expected[what].as_str().unwrap());
            for (path, wanted) in paths.iter().zip(wanted) {
                let Some(copy) = theme.get(path).copied() else { continue };
                let shifted = if what == "decrease" { theme.decrease(&copy, 1) } else { theme.decrease(&copy, -2) };
                let ambiguous = shifted == copy && path != "background.raised.base";
                if pack(shifted) != wanted && !ambiguous {
                    failures.push(format!("{key}: {what} of a copy of {path} is {}, expected {wanted}", pack(shifted)));
                }
            }
        }
    }
    report(failures, builtins.len());
}

/// The raw V1 assets, migrated in Rust as custom themes, give the same tokens as the TypeScript migration.
#[test]
fn v1_migration_matches_the_typescript_migration() {
    let fixture = fixture();
    let paths = paths(&fixture);
    let mut failures = Vec::new();
    let mut checked = 0;
    for (key, expected) in fixture["builtins"].as_object().unwrap() {
        let [name, requested] = key.splitn(2, '/').collect::<Vec<_>>()[..] else { panic!("{key}") };
        // The built-in opencode theme is the V2 document; assets/opencode.json is an unused V1 copy.
        if name == "opencode" {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(format!("{ASSETS}/{name}.json")) else { continue };
        let mut catalog = Catalog::default();
        catalog.set_custom(IndexMap::from([(name.to_owned(), serde_json::from_str(&raw).unwrap())]));
        let loaded = catalog.load(name, mode(requested)).unwrap();
        failures.extend(compare(&format!("migrated {key}"), &loaded.modes, &loaded.theme, expected, &paths));
        checked += 1;
    }
    report(failures, checked);
}

#[test]
fn system_theme_matches_the_typescript_generator() {
    let fixture = fixture();
    let paths = paths(&fixture);
    let mut failures = Vec::new();
    let system = fixture["system"].as_object().unwrap();
    for (key, expected) in system {
        let [palette, requested] = key.splitn(2, '/').collect::<Vec<_>>()[..] else { panic!("{key}") };
        let colors: TerminalColors = serde_json::from_value(fixture["palettes"][palette].clone()).unwrap();
        let terminal = terminal_mode(&colors).map(mode_name);
        assert_eq!(terminal, expected["terminal"].as_str(), "{key}: terminal mode");
        let mut catalog = Catalog::default();
        catalog.set_system(Some(generate_system(&colors, mode(requested))));
        let loaded = catalog.load("system", mode(requested)).unwrap();
        failures.extend(compare(key, &loaded.modes, &loaded.theme, expected, &paths));
    }
    report(failures, system.len());
}

/// Mini's V1 themes take `migrateV1`: the generated built-in documents, the raw V1 assets migrated in Rust as custom
/// themes, and the `system` theme with and without the terminal's default colors.
#[test]
fn mini_themes_match_the_typescript_migration() {
    let fixture = fixture();
    let paths = paths(&fixture);
    let mut failures = Vec::new();
    let mini = fixture["mini"].as_object().unwrap();
    for (key, expected) in mini {
        let [name, requested] = key.splitn(2, '/').collect::<Vec<_>>()[..] else { panic!("{key}") };
        let mut check = |what: &str, catalog: Catalog, name: &str| {
            let loaded = catalog.load(name, mode(requested)).unwrap();
            failures.extend(compare(&format!("{what} {key}"), &loaded.modes, &loaded.theme, expected, &paths));
        };
        if let Some(palette) = name.strip_prefix("system:") {
            let colors: TerminalColors = serde_json::from_value(fixture["palettes"][palette].clone()).unwrap();
            let mut catalog = Catalog::mini();
            catalog.set_system(Some(generate_system(&colors, mode(requested))));
            check("system", catalog, "system");
            continue;
        }
        check("built-in", Catalog::mini(), name);
        let raw = std::fs::read_to_string(format!("{ASSETS}/{name}.json")).unwrap();
        let mut catalog = Catalog::mini();
        catalog.set_custom(IndexMap::from([(name.to_owned(), serde_json::from_str(&raw).unwrap())]));
        check("migrated", catalog, name);
    }
    report(failures, mini.len());
}

#[test]
fn broken_custom_themes_fail_with_the_typescript_message() {
    let fixture = fixture();
    let errors = fixture["errors"].as_object().unwrap();
    let mut failures = Vec::new();
    for (name, case) in errors {
        let mut catalog = Catalog::default();
        catalog.set_custom(IndexMap::from([(name.clone(), case["source"].clone())]));
        let message = [ThemeMode::Dark, ThemeMode::Light].iter().find_map(|mode| catalog.load(name, *mode).err());
        if message.as_deref() != case["message"].as_str() {
            failures.push(format!("{name}: {message:?}, expected {:?}", case["message"]));
        }
    }
    report(failures, errors.len());
}

#[test]
fn text_selection_defaults_to_focused_primary_action_unless_set() {
    let mut catalog = Catalog::default();
    let fallback = catalog.load("opencode", ThemeMode::Dark).unwrap().theme;
    assert_eq!(fallback.text.selection, fallback.text.action.primary.focused);
    assert_eq!(fallback.background.selection, fallback.background.action.primary.focused);
    assert_ne!(fallback.background.selection, fallback.text.selection);

    let mut document: Value = serde_json::from_str(include_str!("../../src/theme/generated/themes.json")).unwrap();
    let mut custom = document["themes"]
        .as_array_mut()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "opencode")
        .unwrap()["document"]
        .clone();
    custom["base"]["text"]["selection"] = serde_json::json!("#123456");
    custom["base"]["background"]["selection"] = serde_json::json!("#abcdef");
    catalog.set_custom(IndexMap::from([("selection-test".to_owned(), custom)]));
    let explicit = catalog.load("selection-test", ThemeMode::Dark).unwrap().theme;
    assert_eq!(explicit.text.selection, Color::rgba(0x12, 0x34, 0x56, 255));
    assert_eq!(explicit.background.selection, Color::rgba(0xab, 0xcd, 0xef, 255));
}

#[test]
fn find_tokens_default_to_raised_and_focused_unless_set() {
    let mut catalog = Catalog::default();
    let fallback = catalog.load("opencode", ThemeMode::Dark).unwrap().theme;
    assert_eq!(fallback.find.text.current, fallback.text.action.primary.focused);
    assert_eq!(fallback.find.background.r#match, fallback.background.raised.max);
    assert_eq!(fallback.find.background.current, fallback.background.action.primary.focused);

    let mut document: Value = serde_json::from_str(include_str!("../../src/theme/generated/themes.json")).unwrap();
    let mut custom = document["themes"]
        .as_array_mut()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "opencode")
        .unwrap()["document"]
        .clone();
    custom["base"]["find"] = serde_json::json!({
        "text": { "current": "#112233" },
        "background": { "match": "#445566" },
    });
    catalog.set_custom(IndexMap::from([("find-test".to_owned(), custom)]));
    let explicit = catalog.load("find-test", ThemeMode::Dark).unwrap().theme;
    assert_eq!(explicit.find.text.current, Color::rgba(0x11, 0x22, 0x33, 255));
    assert_eq!(explicit.find.background.r#match, Color::rgba(0x44, 0x55, 0x66, 255));
    assert_eq!(explicit.find.background.current, explicit.background.action.primary.focused);
}
