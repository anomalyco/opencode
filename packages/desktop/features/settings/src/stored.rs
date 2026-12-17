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

/// The flat keys kept in `settings.v3`, and where: (flat key, v3 section, v3 key).
const SHARED: [(&str, &str, &str); 26] = [
    ("showAgentPicker", "general", "showCustomAgents"),
    ("modelRoles", "general", "modelRoles"),
    ("foldUserMessages", "general", "foldUserMessages"),
    ("transcriptMedia", "general", "transcriptMedia"),
    ("modelPresets", "general", "modelPresets"),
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
    // Earlier builds wrote `new_navigation`'s object into `appearance.navigation`; recover it into
    // `navigation` once when no navigation object exists there yet.
    let corrupted_nav = v3.as_ref().is_some_and(|v| {
        v.get("navigation").is_none_or(|n| !n.is_object())
            && v.get("appearance").and_then(|a| a.get("navigation")).is_some_and(Value::is_object)
    });
    let flat = match (before_split, rune, v3) {
        (true, Some(rune), _) => rune,
        (_, rune, v3) => flat(rune.unwrap_or_else(|| json!({})), v3.as_ref(), language.as_ref()),
    };
    let settings = Settings::from_json(&flat);
    if before_split || corrupted_nav {
        save(&settings);
    }
    settings
}

/// Written behind; an unchanged set writes nothing.
pub fn save(settings: &Settings) {
    let all = settings.to_json();
    let current_nav = settings.new_navigation.clone();
    let mut rune = all.as_object().cloned().unwrap_or_default();
    storage::update_json(GLOBAL, V3, |v3| {
        for (flat, section, key) in SHARED {
            let value = take(&mut rune, flat);
            let Some(value) = value.map(|v| shared_value(flat, v)) else { continue };
            if flat == "newNavigation" {
                // Preserve the stored navigation object byte-for-byte when nothing in it changed
                // (unrelated preference saves while off) and merge unknown/legacy keys when it did.
                let stored = v3.get("navigation").filter(|v| v.is_object());
                let existing = stored.or_else(|| {
                    v3.get("appearance").and_then(|a| a.get("navigation")).filter(|v| v.is_object())
                });
                let unchanged = match (stored, existing) {
                    (Some(stored), Some(_)) => {
                        crate::new_navigation::NavigationSettings::from_json(stored) == current_nav
                    }
                    (None, None) => current_nav == crate::new_navigation::NavigationSettings::default(),
                    _ => false,
                };
                if unchanged {
                    continue;
                }
                let next = match value {
                    Value::Object(fields) => {
                        const MANAGED: [&str; 17] = [
                            "experimentalEnabled", "seeded", "mode", "tabPosition", "groupBy", "rowDetails", "rowLayout",
                            "show", "showDays", "showProject", "showServer", "rowActions", "subagents", "archived",
                            "runningAtBottom", "autoArchive", "dormant",
                        ];
                        let mut merged = existing.and_then(Value::as_object).cloned().unwrap_or_default();
                        for key in MANAGED {
                            if !fields.contains_key(key) {
                                merged.remove(key);
                            }
                        }
                        for (k, v) in fields {
                            merged.insert(k, v);
                        }
                        Value::Object(merged)
                    }
                    other => other,
                };
                v3.insert(key.to_owned(), next);
                continue;
            }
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
    storage::write_json(GLOBAL, RUNE, &Value::Object(rune));
}

/// The flat form from the split rows.
fn flat(mut rune: Value, v3: Option<&Value>, language: Option<&Value>) -> Value {
    let Some(map) = rune.as_object_mut() else { return rune };
    if let Some(v3) = v3 {
        for (flat, section, key) in SHARED {
            let from = if section.is_empty() { v3.get(key) } else { v3.get(section).and_then(|s| s.get(key)) };
            let Some(value) = from.filter(|v| !v.is_null()) else { continue };
            match flat.split_once('.') {
                Some((outer, inner)) => {
                    object(map, outer).insert(inner.to_owned(), value.clone());
                }
                // Desktop's "" is its default font: the flat form's default is no name.
                None if matches!(flat, "uiFont" | "codeFont") && value.as_str() == Some("") => {}
                None if flat == "newNavigation" && !value.is_object() => {}
                None => {
                    map.insert(flat.to_owned(), value.clone());
                }
            }
        }
    }
    // Only derive navigation when no stored navigation object exists. Existing production or
    // legacy experiment objects are kept intact (including while off with legacy `enabled: false`)
    // so unrelated saves and toggles never overwrite saved choices.
    if map.get("newNavigation").and_then(Value::as_object).is_none()
        && let Some(v3) = v3
    {
        let recovered = v3
            .get("appearance")
            .and_then(|a| a.get("navigation"))
            .filter(|v| v.is_object());
        let nav = recovered.cloned().or_else(|| legacy_navigation(v3));
        if let Some(nav) = nav {
            map.insert("newNavigation".to_owned(), nav);
        }
    }
    if let Some(locale) = language.and_then(|l| l["locale"].as_str()) {
        map.insert("language".to_owned(), json!(locale));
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
    let slot = map.entry(key.to_owned()).or_insert_with(|| json!({}));
    if !slot.is_object() {
        *slot = Value::Object(Map::new());
    }
    let Value::Object(m) = slot else { unreachable!("made an object above") };
    m
}
