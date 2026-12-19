//! Canonical `settings.v3`, `rune.settings`, `language`, `zoom`, and onboarding extraction from
//! Official Desktop's `drafts.sqlite` / legacy `.dat`, `opencode.settings`, and optional renderer
//! `Local Storage/leveldb`.
//!
//! Official references:
//! - `packages/app/src/settings/model.tsx` (`settings.v3`, defaults, `settingsPersistence` migrate)
//! - `packages/app/src/settings/keybinds/migration.ts:9-19` (`migrateKeybinds`)
//! - `packages/desktop/src/main/storage/keys.ts:3-23` (`opencode.settings`)
//! - `packages/ui/src/theme/context.tsx:31-37` (`opencode-theme-id`, `opencode-color-scheme`)

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{Map, Value};

use super::json;
use super::legacy::OfficialState;
use super::leveldb::RendererStorage;
use super::plugins::read_renderer_plugin;
use super::server::{arr_slice, clean_str_list, copy_bool_keys, scrub_server_key, split_scrub_scoped};

const MAX_SETTINGS_V3_BYTES: usize = 512 * 1024;
const MAX_LANGUAGE_BYTES: usize = 256;
const MAX_SPELLCHECK_LANGS: usize = 16;

/// Official Electron keybind ID renames (`packages/app/src/settings/keybinds/migration.ts:9-19`).
/// Disjoint from Rune's `crates/opencode-ui/src/keymap/overrides.rs::RENAMES`. Order is preserved
/// (`summary.toggle` then `session.summary.toggle` -> `details.toggle`); an explicit binding on
/// the new ID (including `"none"`) always wins.
const ELECTRON_KEYBIND_RENAMES: &[(&str, &str)] = &[
    ("home.sessions.search.focus", "sessions.search"),
    ("app.checkForUpdates", "updater.check"),
    ("server.pair", "pairing.open"),
    ("server.ssh.add", "ssh.add"),
    ("debugBar.toggle", "debug.toggle"),
    ("session.btw", "btw.ask"),
    ("summary.toggle", "details.toggle"),
    ("session.summary.toggle", "details.toggle"),
];

pub(super) struct ExtractedSettings {
    /// Final serialized `settings.v3` string to write into `opencode.global.dat`.
    pub(super) v3_json: Option<String>,
    /// Synthesized `rune.settings` JSON string (only when at least one field was extracted).
    pub(super) rune_settings_json: Option<String>,
    /// Validated `{"locale": "..."}` JSON string.
    pub(super) language_json: Option<String>,
    /// Validated UI zoom factor (`0.25..=4.0`).
    pub(super) zoom_json: Option<String>,
    /// Explicit vertical sidebar open state (`appearance.sidebarOpen`, defaulting to `true` in
    /// Electron `settings/model.tsx:671`, NOT `layout.sidebar.opened` which defaults to `false`).
    pub(super) sidebar_open: Option<bool>,
    /// True when Electron's onboarding should be treated as already complete.
    pub(super) onboarding_complete: bool,
}

/// Collects all raw HTTP server URL strings from `server.list` so collision detection spans
/// `server.list` and `autoApproveProjects` in one shared raw-to-canonical map.
fn raw_server_list_urls(state: &OfficialState<'_>) -> Vec<String> {
    let Ok(Some(raw)) = super::server::read_server(state) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else { return Vec::new() };
    arr_slice(v.get("list"))
        .iter()
        .filter_map(|entry| match entry {
            Value::String(s) => Some(s.as_str()),
            Value::Object(m) => m.get("http").and_then(|h| h.get("url")).or_else(|| m.get("url")).and_then(Value::as_str),
            _ => None,
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Extracts and transforms all global settings rows without ever splicing partial fields from a
/// stale secondary `settings.v3` copy.
pub(super) fn extract_settings(
    dir: &Path,
    state: &OfficialState<'_>,
    native_settings: &Value,
    renderer: &RendererStorage,
    notes: &mut Vec<String>,
) -> Result<ExtractedSettings, String> {
    let server_urls = raw_server_list_urls(state);
    // 1. Canonical single-source `settings.v3`: `default.dat` is Electron's real writer
    //    (`settings/model.tsx:447`, `renderer/platform/storage.ts:50`). Fall back to
    //    `opencode.global.dat` ONLY if `default.dat` is absent, oversized, or not a JSON object.
    let mut v3_obj = read_valid_object(state, "default.dat", "settings.v3", MAX_SETTINGS_V3_BYTES, notes)?;
    if v3_obj.is_none() {
        v3_obj = read_valid_object(state, "opencode.global.dat", "settings.v3", MAX_SETTINGS_V3_BYTES, notes)?;
    }

    let has_v3 = v3_obj.is_some();

    // Check `plugin.review.mobileDiff` (`{ wrap: bool }`, fallback `extension.review.mobileDiff`).
    let plugin_mobile_diff_wrap =
        read_renderer_plugin(state, "review", "mobileDiff")?.and_then(|v| v.get("wrap")?.as_bool());

    // Extract `appearance.sidebarOpen` (`settings/model.tsx:179,671` defaults to `true`).
    let sidebar_open = v3_obj.as_ref().and_then(|m| m.get("appearance")?.as_object()?.get("sidebarOpen")?.as_bool());

    // Electron gates `newCodeModeTimeline` behind `newTimeline` (`message-timeline.tsx:114`).
    // Migrate only the effective visible value to Rune's flat `rune.settings.newCodeModeTimeline`.
    let effective_code_mode_timeline = v3_obj.as_ref().and_then(|m| {
        let g = m.get("general")?.as_object()?;
        let cm = g.get("newCodeModeTimeline")?.as_bool()?;
        let nt = g.get("newTimeline").and_then(Value::as_bool).unwrap_or(false);
        Some(cm && nt)
    });

    let v3_json = match v3_obj {
        Some(mut map) => {
            migrate_keybinds(&mut map);
            migrate_legacy_timeline_detail(&mut map);
            migrate_legacy_navigation(&mut map);
            normalize_scoped_project_maps(&mut map, &server_urls);
            sanitize_font_size(&mut map);
            if let Some(wrap) = plugin_mobile_diff_wrap {
                let general = map.entry("general".to_owned()).or_insert_with(|| Value::Object(Map::new()));
                if let Some(gm) = general.as_object_mut() {
                    gm.insert("mobileDiffWrap".into(), Value::Bool(wrap));
                }
            }
            Some(Value::Object(map).to_string())
        }
        None => plugin_mobile_diff_wrap.map(|wrap| json::pair("general", json::pair("mobileDiffWrap", Value::Bool(wrap))).to_string()),
    };

    // 2. Synthesize `rune.settings` from Electron's native `opencode.settings`, dismissal rows,
    //    effective `newCodeModeTimeline`, and optional `oc://renderer` LevelDB theme/scheme.
    let mut rune = Map::new();
    for (src, dst) in [("pinchZoomEnabled", "pinchZoom"), ("spellcheckEnabled", "spellcheck")] {
        if let Some(b) = native_settings.get(src).and_then(Value::as_bool) {
            rune.insert(dst.into(), Value::Bool(b));
        }
    }
    let langs = clean_str_list(arr_slice(native_settings.get("spellcheckLanguages")), MAX_SPELLCHECK_LANGS, |s| {
        let trimmed = s.trim();
        is_valid_bcp47_tag(trimmed).then_some(trimmed)
    });
    if !langs.is_empty() {
        rune.insert("spellcheckLanguages".into(), Value::Array(langs));
    }
    if let Some(ns) = native_settings.as_object() {
        copy_bool_keys(ns, &mut rune, &["keepServiceRunning", "backgroundNoticeShown"]);
    }
    match state.get("opencode.global.dat", "chatgpt-plan-welcome.v1", 512)? {
        Some(raw) => {
            if let Ok(v) = serde_json::from_str::<Value>(&raw)
                && v.get("seen").and_then(Value::as_bool) == Some(true)
            {
                rune.insert("chatgptPlanWelcomeSeen".into(), Value::Bool(true));
            }
        }
        None if state.is_oversized("opencode.global.dat", "chatgpt-plan-welcome.v1", 512) => {
            notes.push("skipped oversized opencode.global.dat/chatgpt-plan-welcome.v1 (> 512 B)".into());
        }
        None => {}
    }
    if let Some(on) = effective_code_mode_timeline {
        rune.insert("newCodeModeTimeline".into(), Value::Bool(on));
    }
    if let Some(theme) = &renderer.theme_id {
        rune.insert("theme".into(), Value::from(theme.as_str()));
    }
    if let Some(scheme) = &renderer.color_scheme {
        rune.insert("appearance".into(), Value::from(scheme.as_str()));
    }
    let rune_settings_json = (!rune.is_empty()).then(|| Value::Object(rune).to_string());

    // 3. Language: valid SQLite `language` row wins over `Local Storage` warm caches.
    let language_json = extract_language(state, renderer)?;

    // 4. UI zoom (`opencode.settings["zoomLevel"]`, finite `0.25..=4.0`).
    let zoom_json = native_settings
        .get("zoomLevel")
        .and_then(Value::as_f64)
        .filter(|z| z.is_finite() && (0.25..=4.0).contains(z))
        .map(|z| Value::from(z).to_string());

    // 5. Onboarding completion: respect explicit boolean in `opencode.settings`; if absent on an
    //    existing Electron profile (`packages/desktop/src/main/storage/install-state.ts:1-13`),
    //    treat as complete when `opencode.settings` (even empty or malformed), `settings.v3`,
    //    state rows, or `window-state-*.json` exist so returning users never get a surprise
    //    Default Project.
    let onboarding_complete = match native_settings.get("firstLaunchOnboardingComplete").and_then(Value::as_bool) {
        Some(explicit) => explicit,
        None => {
            dir.join("opencode.settings").exists()
                || has_v3
                || state.has_any()
                || super::snapshot::has_window_state_files(dir)?
        }
    };

    Ok(ExtractedSettings {
        v3_json,
        rune_settings_json,
        language_json,
        zoom_json,
        sidebar_open,
        onboarding_complete,
    })
}

fn read_valid_object(
    state: &OfficialState<'_>,
    ns: &str,
    key: &str,
    max_bytes: usize,
    notes: &mut Vec<String>,
) -> Result<Option<Map<String, Value>>, String> {
    if state.is_oversized(ns, key, max_bytes) {
        notes.push(format!("skipped oversized {ns}/{key} (> {max_bytes} B)"));
        return Ok(None);
    }
    let Some(raw) = state.get(ns, key, max_bytes)? else { return Ok(None) };
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(map)) => Ok(Some(map)),
        _ => {
            notes.push(format!("skipped malformed {ns}/{key}"));
            Ok(None)
        }
    }
}

fn extract_language(state: &OfficialState<'_>, renderer: &RendererStorage) -> Result<Option<String>, String> {
    let locale = state
        .get("opencode.global.dat", "language", MAX_LANGUAGE_BYTES)?
        .and_then(|raw| parse_locale_json(&raw))
        .or_else(|| renderer.global_language_json.as_deref().and_then(parse_locale_json))
        .or_else(|| renderer.desktop_language.as_deref().filter(|s| is_valid_locale(s)).map(str::to_owned));
    Ok(locale.map(|loc| json::pair("locale", Value::String(loc)).to_string()))
}

fn parse_locale_json(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<Value>(raw.strip_prefix('\u{feff}').unwrap_or(raw)).ok()?;
    let loc = v.get("locale")?.as_str()?.trim();
    is_valid_locale(loc).then(|| loc.to_owned())
}

fn is_valid_locale(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn is_valid_bcp47_tag(s: &str) -> bool {
    !s.is_empty() && s.len() <= 35 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Normalizes `<scope>\0<projectID>` keys in `permissions.autoApproveProjects` and
/// `workspaces.lastUsed` through `scrub_server_key` so URL canonicalization cannot orphan an
/// explicit per-project denial. On collision in `autoApproveProjects`, `false` (deny) ALWAYS wins.
fn normalize_scoped_project_maps(v3: &mut Map<String, Value>, server_urls: &[String]) {
    let norm_key = |raw: &str| -> Option<(Option<String>, String)> {
        if raw.contains('\0') {
            let (canon, project_id) = split_scrub_scoped(raw)?;
            Some((Some(canon.clone()), format!("{canon}\0{project_id}")))
        } else {
            (!raw.is_empty()).then(|| (None, raw.to_owned()))
        }
    };
    if let Some(perms) = v3.get_mut("permissions").and_then(Value::as_object_mut)
        && let Some(raw_map) = perms.get("autoApproveProjects").and_then(Value::as_object)
    {
        // Build ONE shared raw-to-canonical map across BOTH `server.list` and `autoApproveProjects`.
        let mut all_collisions: HashSet<String> = HashSet::new();
        let mut raw_for_canon: HashMap<String, String> = HashMap::new();
        let mut record_raw = |raw_scope: &str| {
            let trimmed = raw_scope.trim();
            if let Some(canon) = scrub_server_key(trimmed)
                && let Some(prev) = raw_for_canon.insert(canon.clone(), trimmed.to_owned())
                && prev != trimmed
            {
                all_collisions.insert(canon);
            }
        };
        for u in server_urls {
            record_raw(u);
        }
        for raw_scope in raw_map.keys().filter_map(|k| k.split_once('\0').map(|(s, _)| s)) {
            record_raw(raw_scope);
        }
        let mut clean = Map::new();
        for (k, v) in raw_map {
            let (Some(b), Some((canon_scope, nk))) = (v.as_bool(), norm_key(k)) else { continue };
            // Fail closed on any colliding canonical scope: keep `false` denials, NEVER import `true`
            // (so one URL's explicit grant cannot broaden approval onto a sibling URL whose default was false).
            if canon_scope.as_deref().is_some_and(|s| all_collisions.contains(s)) {
                if !b {
                    clean.insert(nk, Value::Bool(false));
                }
                continue;
            }
            let merged = clean.get(&nk).and_then(Value::as_bool).map_or(b, |prev| prev && b);
            clean.insert(nk, Value::Bool(merged));
        }
        perms.insert("autoApproveProjects".into(), Value::Object(clean));
    }
    if let Some(ws) = v3.get_mut("workspaces").and_then(Value::as_object_mut)
        && let Some(raw_map) = ws.get("lastUsed").and_then(Value::as_object)
    {
        let mut clean = Map::new();
        for (k, v) in raw_map {
            if let (Some(s), Some((_, nk))) = (v.as_str(), norm_key(k)) {
                clean.entry(nk).or_insert_with(|| Value::from(s));
            }
        }
        ws.insert("lastUsed".into(), Value::Object(clean));
    }
}

/// Clamps `appearance.fontSize` to safe px bounds (`10..=24`), removing non-finite/invalid values.
fn sanitize_font_size(v3: &mut Map<String, Value>) {
    let Some(app) = v3.get_mut("appearance").and_then(Value::as_object_mut) else { return };
    if let Some(val) = app.get("fontSize").map(|raw| raw.as_f64().filter(|n| n.is_finite())) {
        match val {
            Some(px) => {
                let clamped = px.round().clamp(10.0, 24.0) as u64;
                app.insert("fontSize".into(), Value::from(clamped));
            }
            None => {
                app.remove("fontSize");
            }
        }
    }
}

/// Applies Electron's `migrateKeybinds` (`packages/app/src/settings/keybinds/migration.ts:9-19`).
fn migrate_keybinds(v3: &mut Map<String, Value>) {
    let Some(kb) = v3.get_mut("keybinds").and_then(Value::as_object_mut) else { return };
    for &(old_id, new_id) in ELECTRON_KEYBIND_RENAMES {
        if let Some(old_val) = kb.remove(old_id)
            && old_val.is_string()
            && !kb.contains_key(new_id)
        {
            kb.insert(new_id.to_owned(), old_val);
        }
    }
    // Drop non-string invalid entries individually (`settings/model.tsx:258`).
    kb.retain(|_, v| v.is_string());
}

/// Migrates pre-#71934 `appearance.tabLayout` / `general.sidebarOrganize` into `navigation`
/// when `navigation` is absent, non-object, or still carries `enabled: false` (matching
/// `v2.5.1`'s `shell/navigation/seed.ts`).
fn migrate_legacy_navigation(v3: &mut Map<String, Value>) {
    if let Some(nav) = v3.get("navigation").and_then(Value::as_object)
        && nav.get("enabled").and_then(Value::as_bool) != Some(false)
    {
        return;
    }
    // v2.5.1 reads an absent `tabLayout` as its default, `horizontal`.
    let tab_layout = v3.get("appearance").and_then(|a| a.get("tabLayout")).and_then(Value::as_str).or(Some("horizontal"));
    let proto_nav = v3.get("appearance").and_then(|a| a.get("navigation")).and_then(Value::as_str);
    let organize = v3.get("general").and_then(|g| g.get("sidebarOrganize")).and_then(Value::as_str);
    let derived = match organize {
        Some("consolidated") if proto_nav == Some("tabs") => Some(json::str_obj(&[
            ("mode", "tabs"),
            ("tabPosition", if tab_layout == Some("horizontal") { "top" } else { "side" }),
        ])),
        Some("consolidated") => Some(json::str_obj(&[("mode", "sessions")])),
        _ => match tab_layout {
            Some("horizontal") => Some(json::str_obj(&[("mode", "tabs"), ("tabPosition", "top")])),
            Some("inbox") => Some(json::obj(&mut [
                ("mode", Value::from("sessions")),
                ("groupBy", Value::from("status")),
                ("rowDetails", Value::from("detailed")),
                ("rowActions", Value::Array(vec![Value::from("archive")])),
            ])),
            _ if organize == Some("recent") => Some(json::obj(&mut [
                ("mode", Value::from("sessions")),
                ("groupBy", Value::from("none")),
                ("rowActions", Value::Array(Vec::new())),
            ])),
            _ if organize == Some("customize") => Some(json::str_obj(&[("mode", "sessions"), ("groupBy", "project")])),
            Some("vertical") => Some(json::str_obj(&[("mode", "tabs"), ("tabPosition", "side")])),
            _ => None,
        },
    };
    if let Some(nav) = derived {
        v3.insert("navigation".into(), nav);
    }
}

/// Mirrors `settingsPersistence` (`packages/app/src/settings/model.tsx:301-355`):
/// - Synthesizes `general.timelineDetail` ONLY when the key is **absent** (not explicit `null`/invalid).
/// - Also upgrades legacy string shorthand (`"expanded" | "collapsed" | "hidden" | "visible"`).
fn migrate_legacy_timeline_detail(v3: &mut Map<String, Value>) {
    let Some(general) = v3.get_mut("general").and_then(Value::as_object_mut) else { return };
    if let Some(existing) = general.get_mut("timelineDetail") {
        if let Some(td) = existing.as_object_mut() {
            for (k, with_details) in [
                ("shell", true),
                ("edit", true),
                ("thinking", true),
                ("subagents", false),
                ("notices", false),
                ("tools", false),
                ("commentary", false),
            ] {
                if let Some(s) = td.get(k).and_then(Value::as_str).map(str::to_owned)
                    && let Some(obj) = expand_detail_string(k, &s, with_details)
                {
                    td.insert(k.to_owned(), obj);
                }
            }
        }
        return;
    }

    let shell_exp = general.get("shellToolPartsExpanded").and_then(Value::as_bool);
    let edit_exp = general.get("editToolPartsExpanded").and_then(Value::as_bool);
    let reasoning_present = general.contains_key("reasoningMode");
    let reasoning_mode = general.get("reasoningMode").and_then(Value::as_str);
    let show_reasoning = general.get("showReasoningSummaries").and_then(Value::as_bool);
    if shell_exp.is_none() && edit_exp.is_none() && reasoning_mode.is_none() && show_reasoning.is_none() {
        return;
    }

    // Exact match for `legacyTimelineActivity` (`packages/app/src/settings/model.tsx:297-305`):
    // `false` maps to `grouped / collapsed` (NOT `hidden`!).
    let bool_entry = |expanded: Option<bool>| match expanded {
        Some(true) => json::str_obj(&[("placement", "separate"), ("details", "expanded")]),
        _ => json::str_obj(&[("placement", "grouped"), ("details", "collapsed")]),
    };
    let thinking = if reasoning_present {
        match reasoning_mode {
            Some("full") => json::str_obj(&[("placement", "separate"), ("details", "expanded")]),
            Some("hidden") => json::str_obj(&[("placement", "hidden"), ("details", "collapsed")]),
            _ => json::str_obj(&[("placement", "grouped"), ("details", "collapsed")]),
        }
    } else {
        bool_entry(show_reasoning)
    };
    general.insert(
        "timelineDetail".into(),
        json::obj(&mut [
            ("shell", bool_entry(shell_exp)),
            ("edit", bool_entry(edit_exp)),
            ("thinking", thinking),
            ("subagents", json::str_obj(&[("placement", "separate")])),
            ("notices", json::str_obj(&[("placement", "grouped")])),
            ("tools", json::str_obj(&[("placement", "grouped")])),
            ("commentary", json::str_obj(&[("placement", "separate")])),
        ]),
    );
}

/// Exact match for `storedTimelineCategory` (`packages/app/src/settings/model.tsx:277-291`).
fn expand_detail_string(category: &str, s: &str, with_details: bool) -> Option<Value> {
    let placement = if s == "hidden" {
        "hidden"
    } else if category == "subagents" {
        "separate"
    } else if category == "tools" {
        "grouped"
    } else {
        match s {
            "expanded" => "separate",
            "collapsed" => "grouped",
            _ => return None,
        }
    };
    let details = if s == "expanded" { "expanded" } else { "collapsed" };
    if with_details {
        Some(json::str_obj(&[("placement", placement), ("details", details)]))
    } else {
        Some(json::str_obj(&[("placement", placement)]))
    }
}
