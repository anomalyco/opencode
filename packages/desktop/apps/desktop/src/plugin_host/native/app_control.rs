//! The host's own MCP tools for agents, which need no plugin: the ⌥⇧⌘K knobs (`knobs_list`,
//! `knobs_set`, `knobs_reset`, when built with the `knobs` feature) and Settings (`settings_get`,
//! `settings_set`). The client MCP lists them beside the plugins' own tools on local sidecar
//! connections, and [`call`] answers them before a plugin's, so they work in a window whose
//! plugins never started.

use opencode_kit::client_mcp::{McpCall, McpResult, McpTool};
use rune::Tx;
use serde_json::{Map, Value, json};

use crate::App;
#[cfg(feature = "knobs")]
use crate::knobs::agent::{self, Change};
use crate::settings::{Settings, TerminalMarkShell};

const PERMISSIONS_REFUSAL: &str = "permissions: permission approval policy (permissions.autoApprove, permissions.projects) is strictly user-controlled and cannot be modified by agents.";

/// A settings-patch refusal, outlined so the validation and merge paths keep only a call on each error edge.
#[cold]
#[inline(never)]
fn refused(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// The host's MCP tools, listed with the plugins' own (`tools.rune.*` in Code Mode).
pub fn tools() -> Vec<McpTool> {
    let mut list = Vec::with_capacity(5);
    #[cfg(feature = "knobs")]
    list.extend([
        McpTool::new(
            "knobs_list",
            "List OpenCode (Rune)'s live ⌥⇧⌘K knobs: every panel group with each knob's kind, current value, default, range or choices, and whether it is modified. Reads the running window, so it is what the person sees.",
            json!({
                "type": "object",
                "properties": {
                    "group": { "type": "string", "description": "Only this panel group (case-insensitive), e.g. \"Global\", \"Experimental\", \"Timeline\"." },
                    "query": { "type": "string", "description": "Only knobs whose group, name, label or description contains this text (case-insensitive)." },
                    "modifiedOnly": { "type": "boolean", "description": "Only knobs moved off their default (default false)." }
                },
                "additionalProperties": false
            }),
        ),
        McpTool::new(
            "knobs_set",
            "Set OpenCode (Rune)'s live ⌥⇧⌘K knobs by name, the same ones the panel edits: numbers are clamped to their range, switches take true/false, and choices take a label or a 0-based index. Each change persists, syncs Settings-mirrored experiments and readable tables, and repaints exactly as a click in the panel does.",
            json!({
                "type": "object",
                "properties": {
                    "changes": {
                        "type": "array",
                        "minItems": 1,
                        "description": "One entry per knob to move.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "group": { "type": "string", "description": "The knob's panel group, when its name appears in more than one." },
                                "name": { "type": "string", "description": "The knob's name as knobs_list reports it, or its panel label." },
                                "value": {
                                    "type": ["number", "boolean", "string"],
                                    "description": "A number within the knob's range, true/false for a switch, or a choice's label or 0-based index."
                                }
                            },
                            "required": ["name", "value"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["changes"],
                "additionalProperties": false
            }),
        ),
        McpTool::new(
            "knobs_reset",
            "Reset one OpenCode (Rune) live knob, every knob in a group, or all knobs to their defaults, saving and repainting as the panel's Reset does.",
            json!({
                "type": "object",
                "properties": {
                    "group": { "type": "string", "description": "The group to reset, or the group name is in." },
                    "name": { "type": "string", "description": "One knob's name or panel label." },
                    "all": { "type": "boolean", "description": "Reset every knob in every group (default false)." }
                },
                "additionalProperties": false
            }),
        ),
    ]);
    list.extend([
        McpTool::new(
            "settings_get",
            "Read OpenCode (Rune)'s live allowlisted settings as structured JSON, with effective defaults populated and non-local server scopes redacted. Pass section to get one dot-separated key path alone.",
            json!({
                "type": "object",
                "properties": {
                    "section": { "type": "string", "description": "Return just this dot-separated key path of the live settings, e.g. \"appearance\" or \"workspaces.startIn\"." }
                },
                "additionalProperties": false
            }),
        ),
        McpTool::new(
            "settings_set",
            "Change OpenCode (Rune)'s settings with a JSON merge patch of settings_get's writable keys, through the same path Settings' pages use, so saving and live window updates follow. Pass null for \"language\" to reset to system default or for individual \"keybinds\" entries to remove an override. Permission approval policy (\"permissions\"), credentials, and remote server addresses cannot be written.",
            json!({
                "type": "object",
                "properties": {
                    "patch": {
                        "type": "object",
                        "minProperties": 1,
                        "description": "Writable settings keys from settings_get and their new values; a nested object merges into the live value."
                    }
                },
                "required": ["patch"],
                "additionalProperties": false
            }),
        ),
    ]);
    list
}

/// Answers `call` when it names one of the host's tools, leaving the call for the plugins otherwise.
pub fn call(app: &mut App, call: McpCall, tx: &mut Tx) -> Option<McpCall> {
    let result = match call.name.as_str() {
        #[cfg(feature = "knobs")]
        "knobs_list" => knobs_list(app, &call.arguments),
        #[cfg(feature = "knobs")]
        "knobs_set" => knobs_set(app, &call.arguments, tx),
        #[cfg(feature = "knobs")]
        "knobs_reset" => knobs_reset(app, &call.arguments, tx),
        "settings_get" => settings_get(app, &call.arguments),
        "settings_set" => settings_set(app, &call.arguments, tx),
        _ => return Some(call),
    };
    call.respond(result);
    None
}

/// A non-empty string argument.
fn text(arguments: &Value, key: &str) -> Option<String> {
    arguments.get(key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

#[cfg(feature = "knobs")]
fn bool_arg(arguments: &Value, key: &str) -> bool {
    arguments.get(key).and_then(Value::as_bool).unwrap_or(false)
}

#[cfg(feature = "knobs")]
fn knobs_list(app: &App, arguments: &Value) -> McpResult {
    let group = text(arguments, "group");
    let query = text(arguments, "query");
    match agent::list(app, group.as_deref(), query.as_deref(), bool_arg(arguments, "modifiedOnly")) {
        Ok(list) => McpResult::json(list),
        Err(error) => McpResult::error(error),
    }
}

#[cfg(feature = "knobs")]
fn knobs_set(app: &mut App, arguments: &Value, tx: &mut Tx) -> McpResult {
    let Some(changes) = arguments.get("changes").and_then(Value::as_array) else {
        return McpResult::error("Pass changes: an array of { name, value } objects (add group when the name isn't unique).");
    };
    let mut parsed = Vec::new();
    let mut errors = Vec::new();
    for change in changes {
        let name = change.get("name").and_then(Value::as_str).map(str::trim).unwrap_or_default();
        let group = change.get("group").and_then(Value::as_str).map(str::trim).filter(|group| !group.is_empty());
        match change.get("value") {
            Some(value) if !name.is_empty() => parsed.push(Change { group, name, value }),
            _ => errors.push(json!({ "group": group, "name": name, "error": "Each change needs a name and a value." })),
        }
    }
    let mut result = if parsed.is_empty() {
        json!({ "applied": [], "errors": [] })
    } else {
        agent::set(app, &parsed, tx)
    };
    if !errors.is_empty()
        && let Some(slot) = result.get_mut("errors").and_then(Value::as_array_mut)
    {
        slot.extend(errors);
    }
    McpResult::json(result)
}

#[cfg(feature = "knobs")]
fn knobs_reset(app: &mut App, arguments: &Value, tx: &mut Tx) -> McpResult {
    let group = text(arguments, "group");
    let name = text(arguments, "name");
    match agent::reset(app, group.as_deref(), name.as_deref(), bool_arg(arguments, "all"), tx) {
        Ok(result) => McpResult::json(result),
        Err(error) => McpResult::error(error),
    }
}

/// True for `"local\0<projectID>"` or legacy bare `<projectID>` keys, false for any non-`"local"`
/// `<ServerScope>\0<projectID>` key (remote server URLs, tailnet hosts, SSH/WSL scopes).
fn is_local_project_key(key: &str) -> bool {
    if key.is_empty() || key.contains("://") {
        return false;
    }
    match key.split_once('\0') {
        Some(("local", project_id)) => !project_id.is_empty() && !project_id.contains('\0'),
        Some(_) => false,
        None => true,
    }
}

/// Structured allowlisted settings view with all 12 `Option<bool>` effective defaults populated
/// and non-`"local"` `<ServerScope>\0<projectID>` keys redacted from `permissions.projects` and
/// `workspaces.lastUsed`.
fn public_settings_json(st: &Settings) -> Value {
    let mut v = st.to_json();
    if let Some(m) = v.as_object_mut() {
        m.insert("tabGroups".into(), json!(st.tab_groups()));
        m.insert("questionComposer".into(), json!(st.question_composer()));
        m.insert("sidebarSections".into(), json!(st.sidebar_sections()));
        m.insert("smoothTimelineV2".into(), json!(st.smooth_timeline()));
        m.insert("readability".into(), json!(st.readability()));
        m.insert("styledMenus".into(), json!(st.styled_menus()));
        m.insert("snoozeTabs".into(), json!(st.snooze_tabs()));
        m.insert("newCodeModeTimeline".into(), json!(st.new_code_mode_timeline()));
        m.insert("transcriptMedia".into(), json!(st.transcript_media()));
        m.insert("modelPresets".into(), json!(st.model_presets()));
        m.insert("modelPresetsList".into(), json!(st.model_presets_list()));
        m.insert("modelRoles".into(), json!(st.model_roles()));
        m.insert("timelineTiles".into(), json!(st.timeline_tiles()));
        m.insert("sources".into(), json!(st.sources()));
        m.insert("findPreviews".into(), json!(st.find_previews()));
        if let Some(projects) = m.get_mut("permissions").and_then(|p| p.get_mut("projects")).and_then(Value::as_object_mut) {
            projects.retain(|k, _| is_local_project_key(k));
        }
        if let Some(last_used) = m.get_mut("workspaces").and_then(|w| w.get_mut("lastUsed")).and_then(Value::as_object_mut) {
            last_used.retain(|k, _| is_local_project_key(k));
        }
    }
    v
}

fn settings_get(app: &App, arguments: &Value) -> McpResult {
    let settings = public_settings_json(&app.settings);
    let Some(section) = text(arguments, "section") else {
        return McpResult::json(json!({ "settings": settings }));
    };
    match settings.pointer(&pointer(&section)) {
        Some(value) => McpResult::json(json!({ "section": section, "settings": value })),
        None => {
            let mut known: Vec<&str> = settings.as_object().map(|live| live.keys().map(String::as_str).collect()).unwrap_or_default();
            known.sort_unstable();
            McpResult::error(format!("No settings key {section:?}. Keys: {}.", known.join(", ")))
        }
    }
}

fn settings_set(app: &mut App, arguments: &Value, tx: &mut Tx) -> McpResult {
    let Some(patch) = arguments.get("patch").and_then(Value::as_object) else {
        return McpResult::error("Pass patch: an object of settings keys and their new values (settings_get lists every key).");
    };
    match patch_settings(app, patch, tx) {
        Ok(result) => McpResult::json(result),
        Err(error) => McpResult::error(error),
    }
}

fn validate_patch_sections(patch: &Map<String, Value>) -> Result<(), String> {
    if patch.contains_key("permissions") {
        return Err(PERMISSIONS_REFUSAL.to_owned());
    }
    if let Some(terminal) = patch.get("terminal") {
        let Some(term_obj) = terminal.as_object() else {
            return Err("terminal: expected an object with optionAsMeta and/or marks.".to_owned());
        };
        if let Some(marks) = term_obj.get("marks") {
            let Some(items) = marks.as_array() else {
                return Err("terminal.marks: expected an array of shell ids.".to_owned());
            };
            let valid = TerminalMarkShell::ALL.map(TerminalMarkShell::id);
            for (i, item) in items.iter().enumerate() {
                let Some(id) = item.as_str() else {
                    return Err(refused(format_args!("terminal.marks: {item} isn't a shell id (valid: {}).", valid.join(", "))));
                };
                if !valid.contains(&id) {
                    return Err(refused(format_args!("terminal.marks: {id:?} isn't a supported shell (valid: {}).", valid.join(", "))));
                }
                if items[..i].iter().any(|prev| prev.as_str() == Some(id)) {
                    return Err(refused(format_args!("terminal.marks: duplicate shell {id:?}.")));
                }
            }
        }
    }
    if let Some(keybinds) = patch.get("keybinds") {
        let Some(entries) = keybinds.as_object() else {
            return Err("keybinds: expected an object mapping command ids to shortcut strings, \"none\", or null.".to_owned());
        };
        for (id, value) in entries {
            if id.trim().is_empty() {
                return Err("keybinds: command id cannot be empty.".to_owned());
            }
            match value {
                Value::Null => {}
                Value::String(spec)
                    if spec == "none"
                        || rune::KeyBindings::parse_alternatives(spec).is_ok_and(|kb| !kb.sequences().is_empty()) => {}
                Value::String(spec) => {
                    return Err(refused(format_args!("keybinds.{id}: {spec:?} isn't a valid keybind (use a chord like \"mod+k\", \"none\" to unbind, or null to reset).")));
                }
                _ => {
                    return Err(refused(format_args!("keybinds.{id}: expected a keybind string, \"none\", or null.")));
                }
            }
        }
    }
    if let Some(last_used) = patch.get("workspaces").and_then(|w| w.get("lastUsed")) {
        let Some(entries) = last_used.as_object() else {
            return Err("workspaces.lastUsed: expected an object mapping local project keys to \"default\" or \"workspace\".".to_owned());
        };
        for key in entries.keys() {
            if !is_local_project_key(key) {
                return Err("workspaces.lastUsed: non-local server scopes cannot be written.".to_owned());
            }
        }
    }
    Ok(())
}

fn patch_settings(app: &mut App, patch: &Map<String, Value>, tx: &mut Tx) -> Result<Value, String> {
    if patch.is_empty() {
        return Err("patch is empty: name at least one settings key.".to_owned());
    }
    validate_patch_sections(patch)?;
    let baseline = public_settings_json(&app.settings);
    let allowlist = baseline.as_object().ok_or("The live settings aren't an object.")?;
    let unknown: Vec<&str> = patch
        .keys()
        .filter(|key| !allowlist.contains_key(*key))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        let mut valid: Vec<&str> = allowlist.keys().map(String::as_str).filter(|&k| k != "permissions").collect();
        valid.sort_unstable();
        return Err(refused(format_args!("Unknown settings key(s): {}. Writable keys: {}.", unknown.join(", "), valid.join(", "))));
    }

    // Merge into raw `app.settings.to_json()` so untouched `Option<bool>` (`None`) fields are never
    // polluted onto disk.
    let mut merged = app.settings.to_json();
    let merged_obj = merged.as_object_mut().ok_or("The live settings aren't an object.")?;
    let enabling_unseeded_nav = !app.settings.new_navigation.seeded
        && patch.get("newNavigation").and_then(|v| v.get("enabled")).and_then(Value::as_bool) == Some(true)
        && patch.get("newNavigation").and_then(|v| v.get("seeded")).and_then(Value::as_bool) != Some(false);
    if enabling_unseeded_nav {
        let seeded = crate::settings::new_navigation::seed(
            app.settings.tab_layout,
            app.settings.sidebar_organize,
            app.settings.navigation,
            app.settings.tab_grouping,
            &app.settings.new_navigation,
        );
        merged_obj.insert("newNavigation".to_owned(), seeded.to_json());
    }
    let mut leaves: Vec<(String, Option<Value>)> = Vec::new();
    merge(merged_obj, patch, "", &mut leaves)?;

    // Parse back through `Settings::from_json` and preserve any non-local `workspaces.lastUsed`
    // entries untouched on disk while redacting them from the public MCP view.
    let mut settings = Settings::from_json(&merged);
    for (k, v) in &app.settings.last_used {
        if !is_local_project_key(k) {
            settings.last_used.insert(k.clone(), v.clone());
        }
    }
    let after = public_settings_json(&settings);
    for (path, want) in &leaves {
        match want {
            Some(want) if after.pointer(path) != Some(want) => {
                let kept = after.pointer(path).map_or_else(|| "nothing".to_owned(), Value::to_string);
                return Err(refused(format_args!("{}: {} isn't a value the app keeps (it keeps {}).", label(path), want, kept)));
            }
            None if after.pointer(path).is_some() => {
                return Err(refused(format_args!("{}: could not remove entry.", label(path))));
            }
            _ => {}
        }
    }
    let updated: Vec<String> = leaves.iter().map(|(path, _)| label(path)).collect();
    let prev = (*app.settings).clone();
    if !prev.new_navigation.seeded && settings.new_navigation.enabled {
        crate::shell::navigation::migrate::run(app);
    }
    app.change_settings(|live| *live = settings);
    app.apply_settings_diff(&prev, tx);
    Ok(json!({ "updated": updated, "settings": after }))
}

/// Merges `patch` into `target` as RFC 7396 JSON Merge Patch does (allowing `null` to reset
/// `"language"` to system default and to delete individual `"keybinds"` entries, while rejecting
/// `null` on non-nullable fields), recording every touched leaf as `(pointer, expected_value)`.
fn merge(
    target: &mut Map<String, Value>,
    patch: &Map<String, Value>,
    pointer: &str,
    leaves: &mut Vec<(String, Option<Value>)>,
) -> Result<(), String> {
    for (key, value) in patch {
        let mut path = String::with_capacity(pointer.len() + 1 + key.len());
        path.push_str(pointer);
        path.push('/');
        push_escaped(&mut path, key);
        if path == "/permissions" || path.starts_with("/permissions/") {
            return Err(PERMISSIONS_REFUSAL.to_owned());
        }
        match value {
            Value::Null if path == "/language" => {
                target.insert(key.clone(), Value::Null);
                leaves.push((path, Some(Value::Null)));
            }
            Value::Null if pointer == "/keybinds" => {
                target.remove(key);
                leaves.push((path, None));
            }
            Value::Null => {
                return Err(refused(format_args!("{}: null isn't a settings value; set the default instead.", label(&path))));
            }
            Value::Object(nested) if !nested.is_empty() => {
                let slot = target.entry(key.clone()).or_insert_with(|| Value::Object(Map::new()));
                if !slot.is_object() {
                    *slot = Value::Object(Map::new());
                }
                if let Some(slot) = slot.as_object_mut() {
                    merge(slot, nested, &path, leaves)?;
                }
            }
            _ => {
                target.insert(key.clone(), value.clone());
                leaves.push((path, Some(value.clone())));
            }
        }
    }
    Ok(())
}

/// Appends one key of a JSON pointer, escaped as RFC 6901 asks.
fn push_escaped(out: &mut String, key: &str) {
    let mut last = 0;
    for (i, b) in key.bytes().enumerate() {
        let repl = match b {
            b'~' => "~0",
            b'/' => "~1",
            _ => continue,
        };
        out.push_str(&key[last..i]);
        out.push_str(repl);
        last = i + 1;
    }
    out.push_str(&key[last..]);
}

/// A dotted settings path as the JSON pointer `Value::pointer` takes.
fn pointer(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 1);
    for part in path.split('.').filter(|part| !part.is_empty()) {
        out.push('/');
        push_escaped(&mut out, part);
    }
    out
}

/// A JSON pointer as a settings path, for messages and results.
fn label(pointer: &str) -> String {
    let trimmed = pointer.trim_start_matches('/');
    let bytes = trimmed.as_bytes();
    let mut out = String::with_capacity(trimmed.len());
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' => {
                out.push_str(&trimmed[last..i]);
                out.push('.');
                i += 1;
                last = i;
            }
            b'~' => match bytes.get(i + 1).copied() {
                Some(b'1') => {
                    out.push_str(&trimmed[last..i]);
                    out.push('/');
                    i += 2;
                    last = i;
                }
                Some(b'0') => {
                    out.push_str(&trimmed[last..i]);
                    out.push('~');
                    i += 2;
                    last = i;
                }
                _ => i += 1,
            },
            _ => i += 1,
        }
    }
    out.push_str(&trimmed[last..]);
    out
}
