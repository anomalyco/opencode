//! Where the preferences are kept: what Desktop has too in Desktop's `settings.v3` shape
//! (`packages/app/src/settings/model.tsx`, the `opencode.global.dat` namespace) and the language
//! in Desktop's `language` (`runtime/i18n/language.tsx`), so a profile seeded from Desktop, and
//! Desktop's plugins reading `settings.v3`, see the same values; the rest, Rune's own, under
//! `rune.settings`. `Settings::{to_json, from_json}` stay the one flat form in memory; this
//! translates it. Fields of `settings.v3` the app doesn't know (`general.releaseNotes`,
//! `sessionSummary`, …) are kept as they are.

use opencode_platform::storage;
use serde_json::{Map, Value, json};

use crate::Settings;
use crate::types::{CODE_FONTS, UI_FONTS};

pub(crate) const GLOBAL: &str = "opencode.global.dat";
const V3: &str = "settings.v3";
const RUNE: &str = "rune.settings";
const LANGUAGE: &str = "language";
/// One-time marker in `rune.settings` recording that the `foldUserMessages` default flip has run.
const FOLD_USER_DEFAULT_ON: &str = "foldUserMessagesDefaultOn";
/// One-time marker in `rune.settings` recording that the sidebar `showTime` default flip has run.
const NAV_TIME_DEFAULT_ON: &str = "navigationTimeDefaultOn";

/// The flat keys kept in `settings.v3`, and where: (flat key, v3 section, v3 key).
static SHARED: [(&str, &str, &str); 25] = [
    ("showAgentPicker", "general", "showCustomAgents"),
    ("modelRoles", "general", "modelRoles"),
    ("foldUserMessages", "general", "foldUserMessages"),
    ("transcriptMedia", "general", "transcriptMedia"),
    ("sharedSidePanel", "general", "sharedSidePanel"),
    ("mobileTitlebarPosition", "general", "mobileTitlebarPosition"),
    ("mobileDiffWrap", "general", "mobileDiffWrap"),
    ("followUpBehavior", "general", "followUpBehavior"),
    ("timelineDetail", "general", "timelineDetail"),
    ("timelineWidth", "general", "timelineWidth"),
    ("backgroundActivity", "general", "backgroundActivity"),
    ("showTurnDiffs", "general", "showTurnDiffs"),
    ("wrapCodeBlocks", "general", "wrapCodeBlocks"),
    ("newNavigation", "", "navigation"),
    ("reduceMotion", "appearance", "reduceMotion"),
    ("uiFont", "appearance", "sans"),
    ("codeFont", "appearance", "mono"),
    ("terminalFontName", "appearance", "terminal"),
    ("fontSize", "appearance", "fontSize"),
    ("keybinds", "", "keybinds"),
    ("workspaces", "", "workspaces"),
    ("notifications", "", "notifications"),
    ("sounds", "", "sounds"),
    ("permissions.autoApprove", "permissions", "autoApprove"),
    ("permissions.projects", "permissions", "autoApproveProjects"),
];

/// The preferences, from memory (the boot packet before the first frame). A profile from before
/// the split keeps everything under `rune.settings`: it's split on this read, once.
pub fn load() -> Settings {
    let rune = storage::read_json(GLOBAL, RUNE).filter(Value::is_object);
    let v3 = storage::read_json(GLOBAL, V3).filter(Value::is_object);
    let language = storage::read_json(GLOBAL, LANGUAGE);
    let before_split = rune.as_ref().is_some_and(|r| r.get("showAgentPicker").is_some());
    // Earlier builds wrote `new_navigation`'s object into `appearance.navigation`; recover and rewrite once.
    let corrupted_nav = v3
        .as_ref()
        .and_then(|v| v.get("appearance"))
        .and_then(|a| a.get("navigation"))
        .is_some_and(Value::is_object);
    // Earlier builds defaulted `foldUserMessages` to `false` and persisted that default whenever any
    // setting was saved; flip existing profiles to the new default (`true`) once without overriding
    // a deliberate opt-out recorded after this migration.
    let legacy_fold_default = v3
        .as_ref()
        .and_then(|v| v.get("general"))
        .and_then(|g| g.get("foldUserMessages"))
        .and_then(Value::as_bool)
        == Some(false)
        || rune
            .as_ref()
            .and_then(|r| r.get("foldUserMessages"))
            .and_then(Value::as_bool)
            == Some(false);
    let migrate_fold_default = legacy_fold_default
        && rune
            .as_ref()
            .and_then(|r| r.get(FOLD_USER_DEFAULT_ON))
            .and_then(Value::as_bool)
            != Some(true);
    // Earlier builds defaulted the sidebar's row time to off and persisted that default; flip
    // existing profiles to the new default (`true`) once without overriding an opt-out recorded
    // after this migration.
    let legacy_nav_time_default = v3
        .as_ref()
        .and_then(|v| v.get("navigation"))
        .and_then(|n| n.get("showTime"))
        .and_then(Value::as_bool)
        == Some(false)
        || rune
            .as_ref()
            .and_then(|r| r.get("newNavigation"))
            .and_then(|n| n.get("showTime"))
            .and_then(Value::as_bool)
            == Some(false);
    let migrate_nav_time_default = legacy_nav_time_default
        && rune
            .as_ref()
            .and_then(|r| r.get(NAV_TIME_DEFAULT_ON))
            .and_then(Value::as_bool)
            != Some(true);
    let flat = match (before_split, rune, v3) {
        (true, Some(rune), _) => rune,
        (_, rune, v3) => flat(rune.unwrap_or_else(|| json!({})), v3, language),
    };
    let mut settings = Settings::from_json(&flat);
    if migrate_fold_default {
        settings.fold_user = true;
    }
    if migrate_nav_time_default {
        settings.new_navigation.show_time = true;
    }
    if before_split || corrupted_nav || migrate_fold_default || migrate_nav_time_default {
        save(&settings);
    }
    settings
}

/// Written behind; an unchanged set writes nothing.
pub fn save(settings: &Settings) {
    let mut rune = match settings.to_json() {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    storage::update_json(GLOBAL, V3, |v3| {
        for (flat, section, key) in SHARED {
            let value = take(&mut rune, flat);
            let Some(value) = value.map(|v| shared_value(flat, v)) else { continue };
            let target = if section.is_empty() { &mut *v3 } else { object(v3, section) };
            target.insert(key.to_owned(), value);
        }
    });
    if let Some(Value::Object(p)) = rune.get("permissions")
        && p.is_empty()
    {
        rune.remove("permissions");
    }
    match rune.remove("language") {
        Some(Value::String(locale)) => storage::write_json(GLOBAL, LANGUAGE, &json!({ "locale": locale })),
        _ => storage::delete(GLOBAL, LANGUAGE),
    }
    rune.insert(FOLD_USER_DEFAULT_ON.into(), json!(true));
    rune.insert(NAV_TIME_DEFAULT_ON.into(), json!(true));
    storage::write_json(GLOBAL, RUNE, &Value::Object(rune));
}

/// The flat form from the split rows.
fn flat(mut rune: Value, mut v3: Option<Value>, mut language: Option<Value>) -> Value {
    let Some(map) = rune.as_object_mut() else { return rune };
    if let Some(v3) = v3.as_mut().and_then(Value::as_object_mut) {
        // `SHARED` `(section, key)` pairs are unique and disjoint from `legacy_navigation`'s keys;
        // `v3` is dropped on return, so moving each slot out via `Value::take` avoids cloning.
        for (flat, section, key) in SHARED {
            let from = if section.is_empty() {
                v3.get_mut(key)
            } else {
                v3.get_mut(section).and_then(Value::as_object_mut).and_then(|s| s.get_mut(key))
            };
            let Some(value) = from.filter(|v| !v.is_null()) else { continue };
            match flat.split_once('.') {
                Some((outer, inner)) => {
                    object(map, outer).insert(inner.to_owned(), value.take());
                }
                // Desktop's "" is its default font: the flat form's default is no name.
                None if matches!(flat, "uiFont" | "codeFont") && value.as_str() == Some("") => {}
                None if flat == "newNavigation" && !value.is_object() => {}
                None => {
                    map.insert(flat.to_owned(), value.take());
                }
            }
        }
    }
    let needs_nav_seed = map
        .get("newNavigation")
        .and_then(Value::as_object)
        .is_none_or(|n| n.get("enabled").and_then(Value::as_bool) == Some(false));
    if needs_nav_seed
        && let Some(v3) = v3.as_ref()
        && let Some(nav) = legacy_navigation(v3)
    {
        map.insert("newNavigation".to_owned(), nav);
    }
    if let Some(locale) = language.as_mut().and_then(|l| l.get_mut("locale")).filter(|v| v.is_string()) {
        map.insert("language".to_owned(), locale.take());
    }
    rune
}

/// Derives `navigation` from pre-#71934 `appearance.tabLayout` / `general.sidebarOrganize`
/// when `navigation` is absent, non-object, or still carries `enabled: false` (matching
/// `v2.5.1`'s `shell/navigation/seed.ts`).
fn legacy_navigation(v3: &Value) -> Option<Value> {
    // v2.5.1 reads an absent `tabLayout` as its default, `horizontal`.
    let tab_layout = v3.get("appearance").and_then(|a| a.get("tabLayout")).and_then(Value::as_str).or(Some("horizontal"));
    let proto_nav = v3.get("appearance").and_then(|a| a.get("navigation")).and_then(Value::as_str);
    let organize = v3.get("general").and_then(|g| g.get("sidebarOrganize")).and_then(Value::as_str);
    match organize {
        Some("consolidated") if proto_nav == Some("tabs") => Some(json!({
            "mode": "tabs",
            "tabPosition": if tab_layout == Some("horizontal") { "top" } else { "side" },
        })),
        Some("consolidated") => Some(json!({ "mode": "sessions" })),
        _ => match tab_layout {
            Some("horizontal") => Some(json!({ "mode": "tabs", "tabPosition": "top" })),
            Some("inbox") => Some(json!({
                "mode": "sessions",
                "groupBy": "status",
                "rowDetails": "detailed",
                "rowActions": ["archive"],
            })),
            _ if organize == Some("recent") => Some(json!({
                "mode": "sessions",
                "groupBy": "none",
                "rowActions": [],
            })),
            _ if organize == Some("customize") => Some(json!({
                "mode": "sessions",
                "groupBy": "project",
            })),
            Some("vertical") => Some(json!({ "mode": "tabs", "tabPosition": "side" })),
            _ => None,
        },
    }
}

/// A flat key's value, taken out of `rune` (`a.b` reaches into `a`).
fn take(rune: &mut Map<String, Value>, flat: &str) -> Option<Value> {
    match flat.split_once('.') {
        Some((outer, inner)) => rune.get_mut(outer)?.as_object_mut()?.remove(inner),
        None => rune.remove(flat),
    }
}

/// The value as Desktop keeps it: its default fonts are "".
fn shared_value(flat: &str, value: Value) -> Value {
    let default = match flat {
        "uiFont" => UI_FONTS[0].name,
        "codeFont" => CODE_FONTS[0].name,
        _ => return value,
    };
    if value.as_str() == Some(default) { json!("") } else { value }
}

/// `map[key]` as an object, made one when it isn't.
fn object<'a>(map: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    if !map.get(key).is_some_and(Value::is_object) {
        map.insert(key.to_owned(), Value::Object(Map::new()));
    }
    let Some(Value::Object(m)) = map.get_mut(key) else { unreachable!("made an object above") };
    m
}
