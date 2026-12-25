//! Built-in GUI plugin state migration for Official Desktop cutover.
//!
//! Migrates all compatible built-in plugin stores — including saved **SSH servers**, **WSL distros**,
//! **last-known `plugin.servers` inventory**, **pairing** (`keepScreenActive`, `address`),
//! **browser preferences** (`links`, `agentPages`, `advanced`, `remoteSignIns`) & **site permissions**
//! (`rune.sitePermissions`), **Open in** editor (`plugin.file/openInApp`), **review** (`diff`, `panel`),
//! and **updater** preferences (`releaseNotes`, `autoCheck`, `installOnQuit`, `seen`).
//!
//! Renderer vs. main-process fallback rules differ in Electron:
//! - Renderer stores: `opencode.global.dat` keys `plugin.<id>.<key>` -> `extension.<id>.<key>`
//!   (`packages/app/src/runtime/plugin/stores.ts:42-70`).
//! - Main stores: `state(name = "plugin.<id>", key)` -> `state(name = "extension.<id>", key)` ->
//!   declared legacy sources (`packages/desktop/src/main/plugin/storage.ts:27-47`).
//!
//! Deliberately NOT migrated (genuinely incompatible across runtimes/builds):
//! - `plugin` table (Electron third-party plugins != Rune Psychoscript plugins with SHA-256 trust)
//! - `plugin.updater/ready` (staged Electron build receipt)
//! - `plugin.browser/{history,tabs,restore:*}` (incompatible URI schemes / `tab_<UUID>` vs `u64` IDs)
//! - `plugin.browser/preferences.welcomed` (kept unset so browser cookie-import hint remains visible)

use serde_json::{Map, Value};

use super::json;
use super::legacy::OfficialState;
use super::server::{bounded_str, copy_bool_keys, parse_trimmed_url};

const MAX_PLUGIN_VALUE_BYTES: usize = 128 * 1024;
const MAX_SSH_BYTES: usize = 512 * 1024;
const MAX_SETTINGS_V3_BYTES: usize = 512 * 1024;

fn row_cap(ns: &str, key: &str) -> usize {
    if matches!(ns, "plugin.ssh" | "extension.ssh") && key == "servers" {
        MAX_SSH_BYTES
    } else if matches!(ns, "opencode.global.dat" | "default.dat") && key == "settings.v3" {
        MAX_SETTINGS_V3_BYTES
    } else {
        MAX_PLUGIN_VALUE_BYTES
    }
}
const MAX_WSL_SERVERS: usize = 128;
const MAX_SITE_PERMS: usize = 512;

/// Allow-listed "Open in" app IDs (`features/open-in/src/lib.rs:45-80`,
/// `packages/gui-plugins/src/file/apps.ts:3-25`).
const ALLOWED_OPEN_IN_APPS: &[&str] = &[
    "finder",
    "vscode",
    "cursor",
    "zed",
    "textmate",
    "antigravity",
    "terminal",
    "iterm2",
    "ghostty",
    "warp",
    "xcode",
    "android-studio",
    "intellij",
    "pycharm",
    "webstorm",
    "phpstorm",
    "goland",
    "rustrover",
    "clion",
    "rider",
    "rubymine",
    "datagrip",
    "dataspell",
    "powershell",
    "windows-terminal",
    "pwsh",
    "sublime-text",
];

const ALLOWED_SITE_PERMISSIONS: &[&str] = &["camera", "microphone", "location", "notifications", "clipboard-read"];

/// Distinguishes a truly absent store row from one that is present but malformed/null/oversized,
/// matching `packages/desktop/src/main/plugin/storage.ts:69-99` so a broken current row never
/// resurrects stale legacy connection or consent state.
pub(super) enum RowLookup {
    Absent,
    PresentInvalid,
    Present(Value),
}

impl RowLookup {
    fn into_option(self) -> Option<Value> {
        match self {
            Self::Present(v) => Some(v),
            Self::Absent | Self::PresentInvalid => None,
        }
    }

    fn or_else_absent(self, fallback: impl FnOnce() -> Option<Value>) -> Option<Value> {
        match self {
            Self::Present(v) => Some(v),
            Self::PresentInvalid => None,
            Self::Absent => fallback(),
        }
    }
}

/// Distinguishes an absent row, an unreadable/oversized/malformed-JSON row, and any valid JSON
/// value (including `null`, primitives, arrays, and objects), matching Official Desktop's
/// `Schema.fromJsonString(Persistence.withInitial(...))` semantics
/// (`packages/app/src/runtime/persistence/schema.ts:21-37,50-68`,
/// `packages/app/src/runtime/persistence/storage.ts:232-240,273-335`).
enum JsonLookup {
    Absent,
    Unparseable,
    Valid(Value),
}

fn lookup_json_row(state: &OfficialState<'_>, ns: &str, key: &str) -> Result<JsonLookup, String> {
    if !state.exists(ns, key)? {
        return Ok(JsonLookup::Absent);
    }
    let Some(raw) = state.get(ns, key, row_cap(ns, key))? else {
        return Ok(JsonLookup::Unparseable);
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(v) => Ok(JsonLookup::Valid(v)),
        Err(_) => Ok(JsonLookup::Unparseable),
    }
}

fn lookup_row(state: &OfficialState<'_>, ns: &str, key: &str) -> Result<RowLookup, String> {
    match lookup_json_row(state, ns, key)? {
        JsonLookup::Absent => Ok(RowLookup::Absent),
        JsonLookup::Valid(v) if !v.is_null() => Ok(RowLookup::Present(v)),
        JsonLookup::Valid(_) | JsonLookup::Unparseable => Ok(RowLookup::PresentInvalid),
    }
}

fn lookup_fallback(state: &OfficialState<'_>, ns1: &str, k1: &str, ns2: &str, k2: &str) -> Result<RowLookup, String> {
    match lookup_row(state, ns1, k1)? {
        RowLookup::Absent => lookup_row(state, ns2, k2),
        other => Ok(other),
    }
}

/// Reads a renderer built-in plugin store (`opencode.global.dat`: `plugin.<id>.<key>`, falling
/// back to `extension.<id>.<key>` ONLY when the current row is strictly absent).
pub(super) fn read_renderer_plugin(state: &OfficialState<'_>, plugin_id: &str, key: &str) -> Result<Option<Value>, String> {
    Ok(lookup_fallback(
        state,
        "opencode.global.dat",
        &format!("plugin.{plugin_id}.{key}"),
        "opencode.global.dat",
        &format!("extension.{plugin_id}.{key}"),
    )?
    .into_option())
}

/// Reads a main-process built-in plugin store (`state(name="plugin.<id>", key)`, falling back to
/// `"extension.<id>"` ONLY when the current row is strictly absent).
fn read_main_plugin_strict(state: &OfficialState<'_>, plugin_id: &str, key: &str) -> Result<RowLookup, String> {
    lookup_fallback(state, &format!("plugin.{plugin_id}"), key, &format!("extension.{plugin_id}"), key)
}

/// Unwraps a legacy JSON value.
fn unwrap_json_string(v: Value) -> Value {
    match v {
        Value::String(ref s) => serde_json::from_str::<Value>(s.strip_prefix('\u{feff}').unwrap_or(s)).unwrap_or(v),
        other => other,
    }
}

fn parse_bool_or_enabled(v: Value) -> Option<bool> {
    v.as_bool().or_else(|| v.get("enabled")?.as_bool())
}

/// Collects all compatible built-in plugin stores (including SSH, WSL, `plugin.servers`, pairing,
/// browser preferences & site permissions, file open-in, review, and updater preferences).
pub(super) fn collect_plugin_prefs(
    state: &OfficialState<'_>,
    native_settings: &Value,
    raw_layout: Option<&Value>,
    raw_review_panel: Option<&Value>,
    budget: &mut usize,
    notes: &mut Vec<String>,
) -> Result<Vec<(String, String, String)>, String> {
    let mut rows = Vec::new();
    // packages/gui-plugins/src/ssh/main.ts: a current invalid row must not resurrect stale hosts.
    let ssh = match read_main_plugin_strict(state, "ssh", "servers")? {
        RowLookup::Absent => native_settings.get("ssh.servers").cloned(),
        RowLookup::Present(v) => Some(v),
        RowLookup::PresentInvalid => {
            notes.push("skipped invalid or oversized saved SSH server list".into());
            None
        }
    };
    let ssh = ssh.and_then(|v| sanitize_ssh_servers(v, notes));
    let mut push = |ns: &str, key: &str, val: Value| {
        let text = val.to_string();
        if text.len() <= *budget && (ns == "plugin.ssh" || text.len() <= MAX_PLUGIN_VALUE_BYTES) {
            *budget -= text.len();
            rows.push((ns.to_owned(), key.to_owned(), text));
        } else {
            notes.push(format!("skipped {ns}/{key}: plugin byte limit reached"));
        }
    };
    if let Some(clean) = ssh {
        push("plugin.ssh", "servers", clean);
    }

    // 2. Saved WSL distros (`plugin.wsl/servers`, fallback `extension.wsl/servers`,
    //    then legacy `opencode.settings["wslServers"]`; `gui-plugins/src/wsl/main.ts:25-29`).
    if let Some(clean) = read_main_plugin_strict(state, "wsl", "servers")?
        .or_else_absent(|| native_settings.get("wslServers").cloned())
        .and_then(sanitize_wsl_servers)
    {
        push("plugin.wsl", "servers", clean);
    }

    // 3. Last-known plugin server inventory (`opencode.global.dat`: `plugin.servers` -> `extension.servers`)
    //    so saved SSH/WSL servers render immediately on Frame 1 before their plugins finish probing
    //    (`crates/opencode-plugin-runtime/src/server_sources.rs:191-216`).
    if let Some(clean) = lookup_fallback(state, "opencode.global.dat", "plugin.servers", "opencode.global.dat", "extension.servers")?
        .into_option()
        .as_ref()
        .and_then(sanitize_plugin_servers)
    {
        push("opencode.global.dat", "plugin.servers", clean);
    }

    // 4. Pairing (`keepScreenActive`, legacy `state("opencode.settings", "keepScreenActive")`,
    //    and saved pairing `address`; `gui-plugins/src/pairing/{main,index}.ts`).
    let keep_awake = match read_main_plugin_strict(state, "pairing", "keepScreenActive")? {
        RowLookup::Present(v) => parse_bool_or_enabled(v),
        RowLookup::PresentInvalid => None,
        RowLookup::Absent => state
            .get("opencode.settings", "keepScreenActive", 32)?
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(parse_bool_or_enabled),
    };
    if let Some(on) = keep_awake {
        push("plugin.pairing", "keepScreenActive", Value::Bool(on));
    }
    if let Some(addr) = read_renderer_plugin(state, "pairing", "address")? {
        match addr.get("url") {
            Some(Value::Null) => push("plugin.pairing", "address", json::pair("url", Value::Null)),
            Some(Value::String(u)) => {
                if let Some(clean_url) = validate_pairing_address(u) {
                    push("plugin.pairing", "address", json::pair("url", Value::String(clean_url)));
                }
            }
            _ => {}
        }
    }

    // 5. `plugin.file.app` (`{ app }`, fallback `open.app`) -> `plugin.file / openInApp` (JSON string)
    let open_app = read_renderer_plugin(state, "file", "app")?
        .and_then(|v| v.get("app")?.as_str().map(str::to_owned))
        .or_else(|| {
            state
                .get("opencode.global.dat", "open.app", 1024)
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|v| v.get("app").and_then(Value::as_str).or_else(|| v.as_str()).map(str::to_owned))
        });
    if let Some(app) = open_app.filter(|a| ALLOWED_OPEN_IN_APPS.contains(&a.as_str())) {
        push("plugin.file", "openInApp", Value::String(app));
    }

    // 6. `plugin.review.diff` (fallback `layout.review.diffStyle`) -> `plugin.review / diff`
    let diff_style = read_renderer_plugin(state, "review", "diff")?
        .and_then(|v| v.get("diffStyle")?.as_str().map(str::to_owned))
        .or_else(|| raw_layout.and_then(|l| l.get("review")?.get("diffStyle")?.as_str().map(str::to_owned)));
    if let Some(ds) = diff_style.filter(|s| matches!(s.as_str(), "unified" | "split")) {
        push("plugin.review", "diff", json::pair("diffStyle", Value::String(ds)));
    }

    // 7. `plugin.review.panel` (fallback `review-panel-v2.expandMode`) -> `plugin.review / panel`
    let expand_mode = read_renderer_plugin(state, "review", "panel")?
        .and_then(|v| v.get("expandMode")?.as_str().map(str::to_owned))
        .or_else(|| raw_review_panel.and_then(|r| r.get("expandMode")?.as_str().map(str::to_owned)));
    if let Some(em) = expand_mode.filter(|s| matches!(s.as_str(), "expand" | "collapse")) {
        push("plugin.review", "panel", json::pair("expandMode", Value::String(em)));
    }

    // 8. `plugin.updater`: releaseNotes, autoCheck, installOnQuit, seen (never `ready`)
    if let Some(on) = read_updater_release_notes(state)? {
        push("plugin.updater", "releaseNotes", json::pair("enabled", Value::Bool(on)));
    }
    for key in ["autoCheck", "installOnQuit"] {
        if let Some(on) = read_main_plugin_strict(state, "updater", key)?.into_option().and_then(parse_bool_or_enabled) {
            push("plugin.updater", key, json::pair("enabled", Value::Bool(on)));
        }
    }
    if let Some(seen) = read_updater_seen(state)? {
        push("plugin.updater", "seen", seen);
    }

    // 9. `plugin.browser`: preferences (`links`, `agentPages`, `advanced`, `remoteSignIns`) + `rune.sitePermissions`
    let mut browser_prefs = Map::new();
    if let Some(bp) = read_renderer_plugin(state, "browser", "preferences")?
        && let Some(obj) = bp.as_object()
    {
        copy_bool_keys(obj, &mut browser_prefs, &["links", "agentPages", "advanced"]);
    }
    if let Some(on) = read_main_plugin_strict(state, "browser", "remote-sign-ins")?.into_option().and_then(parse_bool_or_enabled) {
        browser_prefs.insert("remoteSignIns".into(), Value::Bool(on));
    }
    if !browser_prefs.is_empty() {
        push("plugin.browser", "preferences", Value::Object(browser_prefs));
    }
    if let Some(sp) = read_main_plugin_strict(state, "browser", "site-permissions")?.into_option()
        && let Some(clean) = sanitize_site_permissions(&sp)
    {
        push("plugin.browser", "rune.sitePermissions", clean);
    }

    Ok(rows)
}

fn clean_seen_field(v: &Value) -> Option<&str> {
    let s = v.as_str()?.trim();
    (!s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)).then_some(s)
}

/// Allow-lists only `version` (required) and `tag` (optional), dropping legacy keys such as
/// `commit` or unknown fields so Rune's `BOOT_NAMESPACES` boot record stays compact.
fn sanitize_updater_seen(obj: &Map<String, Value>) -> Option<Value> {
    let version = obj.get("version").and_then(clean_seen_field)?;
    let mut out = Map::with_capacity(2);
    out.insert("version".into(), Value::String(version.to_owned()));
    if let Some(tag) = obj.get("tag").and_then(clean_seen_field) {
        out.insert("tag".into(), Value::String(tag.to_owned()));
    }
    Some(Value::Object(out))
}

/// Reads Official Desktop's `releaseNotes` preference following Electron's exact renderer
/// persistence fallback chain (`packages/gui-plugins/src/updater/index.ts:7,14-25`,
/// `packages/app/src/runtime/plugin/stores.ts:39-69`,
/// `packages/app/src/runtime/persistence/storage.ts:232-240,273-335,689-718`,
/// and `packages/app/src/runtime/persistence/schema.ts:21-37,50-68`):
/// 1. `("opencode.global.dat", "plugin.updater.releaseNotes")` — stop-on-present: any existing
///    row (valid JSON or unparseable/oversized) terminates without falling back.
/// 2. Direct `copyFrom` keys in order:
///    - `("opencode.global.dat", "extension.updater.releaseNotes")`
///    - `("default.dat", "extension.updater.releaseNotes")`
///
///    Absent or unparseable/oversized rows continue; any valid JSON terminates immediately
///    (extracting `.enabled` if boolean, else recovering to the default `enabled: true`).
/// 3. Picked `copyFrom` keys (`value?.general?.releaseNotes`):
///    - `("opencode.global.dat", "settings.v3")`
///    - `("default.dat", "settings.v3")`
///
///    Absent, unparseable/oversized, or missing `general.releaseNotes` (`undefined`) continues;
///    any present `general.releaseNotes` terminates immediately (returning its boolean if `bool`,
///    else recovering to the default `enabled: true`).
fn read_updater_release_notes(state: &OfficialState<'_>) -> Result<Option<bool>, String> {
    let extract = |v: Value| v.as_object()?.get("enabled")?.as_bool();
    match lookup_json_row(state, "opencode.global.dat", "plugin.updater.releaseNotes")? {
        JsonLookup::Valid(v) => return Ok(extract(v)),
        JsonLookup::Unparseable => return Ok(None),
        JsonLookup::Absent => {}
    }
    for (ns, key) in [
        ("opencode.global.dat", "extension.updater.releaseNotes"),
        ("default.dat", "extension.updater.releaseNotes"),
    ] {
        if let JsonLookup::Valid(v) = lookup_json_row(state, ns, key)? {
            return Ok(extract(v));
        }
    }
    for (ns, key) in [("opencode.global.dat", "settings.v3"), ("default.dat", "settings.v3")] {
        if let JsonLookup::Valid(Value::Object(obj)) = lookup_json_row(state, ns, key)?
            && let Some(general) = obj.get("general").and_then(Value::as_object)
            && let Some(val) = general.get("releaseNotes")
        {
            return Ok(val.as_bool());
        }
    }
    Ok(None)
}

/// Reads Official Desktop's What's New `seen` record following Electron's exact renderer
/// persistence fallback chain (`packages/gui-plugins/src/updater/index.ts:9,28`,
/// `packages/app/src/runtime/plugin/stores.ts:39-69`,
/// `packages/app/src/runtime/persistence/storage.ts:232-240,273-335,689-718`,
/// `packages/app/src/runtime/persistence/schema.ts:21-37,50-68`,
/// and `packages/desktop/src/renderer/platform/storage.ts`):
/// 1. `("opencode.global.dat", "plugin.updater.seen")` — stop-on-present: any existing row
///    (valid JSON including `{}`, `null`, primitives, arrays, or unparseable/oversized) blocks
///    fallback.
/// 2. Legacy `copyFrom` chain in exact order:
///    - `("opencode.global.dat", "extension.updater.seen")`
///    - `("default.dat", "extension.updater.seen")`
///    - `("opencode.global.dat", "highlights.v1")`
///    - `("default.dat", "highlights.v1")`
///
///    Absent or unparseable/oversized rows continue to the next source; any valid JSON value
///    (`null`, primitive, array, or object) terminates relocation immediately (non-objects and
///    objects without a valid `version` recover to the empty initial store `{}`).
fn read_updater_seen(state: &OfficialState<'_>) -> Result<Option<Value>, String> {
    let extract = |v: Value| match v {
        Value::Object(obj) => sanitize_updater_seen(&obj),
        _ => None,
    };
    match lookup_json_row(state, "opencode.global.dat", "plugin.updater.seen")? {
        JsonLookup::Valid(v) => return Ok(extract(v)),
        JsonLookup::Unparseable => return Ok(None),
        JsonLookup::Absent => {}
    }
    for (ns, key) in [
        ("opencode.global.dat", "extension.updater.seen"),
        ("default.dat", "extension.updater.seen"),
        ("opencode.global.dat", "highlights.v1"),
        ("default.dat", "highlights.v1"),
    ] {
        if let JsonLookup::Valid(v) = lookup_json_row(state, ns, key)? {
            return Ok(extract(v));
        }
    }
    Ok(None)
}

fn sanitize_ssh_servers(raw: Value, notes: &mut Vec<String>) -> Option<Value> {
    let v = unwrap_json_string(raw);
    let Some(list) = v.as_array() else {
        notes.push("skipped malformed saved SSH server list".into());
        return None;
    };
    let out: Vec<Value> = list.iter().filter_map(|item| {
        let id = item.get("id").and_then(super::server::nonempty_str)?;
        let target = item.get("target").and_then(super::server::nonempty_str)?;
        let name = item["name"].as_str().unwrap_or("");
        Some(json::str_obj(&[("id", id), ("target", target), ("name", name)]))
    }).collect();
    if out.len() != list.len() {
        notes.push(format!("skipped {} saved SSH hosts without an ID or target", list.len() - out.len()));
    }
    (!out.is_empty()).then_some(Value::Array(out))
}

fn sanitize_wsl_servers(raw: Value) -> Option<Value> {
    let v = unwrap_json_string(raw);
    let list = v.get("servers").and_then(Value::as_array).or_else(|| v.as_array())?;
    let out: Vec<Value> = list
        .iter()
        .take(MAX_WSL_SERVERS)
        .filter_map(|item| {
            let obj = item.as_object()?;
            let distro = bounded_str(obj.get("distro")?, 256)?;
            let id = obj
                .get("id")
                .and_then(|x| bounded_str(x, 256))
                .map_or_else(|| format!("wsl:{distro}"), str::to_owned);
            Some(json::obj(&mut [("id", Value::String(id)), ("distro", Value::from(distro))]))
        })
        .collect();
    (!out.is_empty()).then(|| json::pair("servers", Value::Array(out)))
}

fn sanitize_plugin_servers(v: &Value) -> Option<Value> {
    let mut out = Map::new();
    for (plugin_id, entry) in v.as_object()?.iter().take(32) {
        if plugin_id.is_empty() || plugin_id.len() > 128 {
            continue;
        }
        let Some(em) = entry.as_object() else { continue };
        let Some(order) = em.get("order").and_then(|o| o.as_i64().or_else(|| o.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64))) else {
            continue;
        };
        let Some(arr) = em.get("servers").and_then(Value::as_array) else { continue };
        let servers: Vec<Value> = arr
            .iter()
            .take(256)
            .filter_map(|s| {
                let sm = s.as_object()?;
                let id = bounded_str(sm.get("id")?, 256)?;
                let name = sm.get("name")?.as_str().filter(|x| x.len() <= 256)?;
                let mut rec = Map::new();
                rec.insert("id".into(), Value::from(id));
                rec.insert("name".into(), Value::from(name));
                if let Some(label) = sm.get("label").and_then(|x| bounded_str(x, 256)) {
                    rec.insert("label".into(), Value::from(label));
                }
                if let Some(listed) = sm.get("listed").and_then(Value::as_bool) {
                    rec.insert("listed".into(), Value::Bool(listed));
                }
                Some(Value::Object(rec))
            })
            .collect();
        out.insert(plugin_id.clone(), json::obj(&mut [("order", Value::from(order)), ("servers", Value::Array(servers))]));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn parse_clean_origin_url(raw: &str, max_len: usize) -> Option<(&str, url::Url)> {
    let (trimmed, parsed) = parse_trimmed_url(raw, max_len)?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    Some((trimmed, parsed))
}

/// Matches `plugins/pairing/init.js:49-65` (`remote.ts::parseAddress`): HTTPS only, no
/// username/password/query/fragment/whitespace/backslash, trailing slashes stripped.
fn validate_pairing_address(raw: &str) -> Option<String> {
    let (_, parsed) = parse_clean_origin_url(raw, 2048)?;
    if parsed.scheme() != "https" || parsed.host_str().is_none_or(str::is_empty) {
        return None;
    }
    let s = parsed.as_str().trim_end_matches('/').to_owned();
    (!s.is_empty()).then_some(s)
}

fn sanitize_site_permissions(v: &Value) -> Option<Value> {
    let out: Vec<Value> = v
        .as_array()?
        .iter()
        .take(MAX_SITE_PERMS)
        .filter_map(|item| {
            let obj = item.as_object()?;
            let origin = canonical_persistable_origin(obj.get("origin")?.as_str()?)?;
            let perm = obj.get("permission")?.as_str().filter(|p| ALLOWED_SITE_PERMISSIONS.contains(p))?;
            let setting = obj.get("setting")?.as_str().filter(|s| matches!(*s, "allow" | "block"))?;
            Some(json::obj(&mut [("origin", Value::String(origin)), ("permission", Value::from(perm)), ("setting", Value::from(setting))]))
        })
        .collect();
    (!out.is_empty()).then_some(Value::Array(out))
}

/// Matches Rune's persistence gate (`crates/browser-pane/src/prompts/store.rs:270-272`):
/// - Rejects `oc-preview:`, non-loopback `http:`, userinfo, query, fragment, backslash, and paths.
/// - Allows `https:` or loopback `http:` (`localhost`, `<label>.localhost`, `127.0.0.0/8`, `[::1]`).
/// - Returns canonical `origin.ascii_serialization()`.
fn canonical_persistable_origin(raw: &str) -> Option<String> {
    let (trimmed, parsed) = parse_clean_origin_url(raw, 512)?;
    if (parsed.path() != "/" && !parsed.path().is_empty()) || trimmed.ends_with('/') {
        return None;
    }
    let host = parsed.host()?;
    let allowed = match parsed.scheme() {
        "https" => true,
        "http" => match host {
            url::Host::Ipv4(v4) => v4.is_loopback(),
            url::Host::Ipv6(v6) => v6.is_loopback(),
            url::Host::Domain(d) => {
                d.eq_ignore_ascii_case("localhost")
                    || (d.len() > ".localhost".len() && d.as_bytes()[d.len() - ".localhost".len()..].eq_ignore_ascii_case(b".localhost") && !d.starts_with('.'))
            }
        },
        _ => false,
    };
    if !allowed {
        return None;
    }
    let canon = parsed.origin().ascii_serialization();
    (canon != "null" && trimmed.eq_ignore_ascii_case(&canon)).then_some(canon)
}
