//! Built-in GUI plugin state migration for Official Desktop cutover.
//!
//! Migrates all compatible built-in plugin stores — including saved **SSH servers**, **WSL distros**,
//! **last-known `plugin.servers` inventory**, **pairing** (`keepScreenActive`, `address`),
//! **browser preferences** (`links`, `agentPages`, `advanced`, `remoteSignIns`) & **site permissions**
//! (`rune.sitePermissions`), **Open in** editor (`plugin.file/openInApp`), **review** (`diff`, `panel`),
//! and **updater** preferences (`releaseNotes`, `autoCheck`, `installOnQuit`).
//!
//! Renderer vs. main-process fallback rules differ in Electron:
//! - Renderer stores: `opencode.global.dat` keys `plugin.<id>.<key>` -> `extension.<id>.<key>`
//!   (`packages/app/src/runtime/plugin/stores.ts:42-70`).
//! - Main stores: `state(name = "plugin.<id>", key)` -> `state(name = "extension.<id>", key)` ->
//!   declared legacy sources (`packages/desktop/src/main/plugin/storage.ts:27-47`).
//!
//! Deliberately NOT migrated (genuinely incompatible across runtimes/builds):
//! - `plugin` table (Electron third-party plugins != Rune Psychoscript plugins with SHA-256 trust)
//! - `plugin.updater/{ready,seen}` (staged Electron build receipt / Electron release-notes version)
//! - `plugin.browser/{history,tabs,restore:*}` (incompatible URI schemes / `tab_<UUID>` vs `u64` IDs)
//! - `plugin.browser/preferences.welcomed` (kept unset so browser cookie-import hint remains visible)

use serde_json::{Map, Value, json};

use super::legacy::OfficialState;

const MAX_PLUGIN_VALUE_BYTES: usize = 128 * 1024;
const MAX_SSH_SERVERS: usize = 256;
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
    "powershell",
    "windows-terminal",
    "pwsh",
    "sublime-text",
];

const ALLOWED_SITE_PERMISSIONS: &[&str] = &[
    "camera",
    "microphone",
    "location",
    "notifications",
    "clipboard-read",
];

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
}

fn lookup_row(state: &OfficialState<'_>, ns: &str, key: &str) -> Result<RowLookup, String> {
    if !state.exists(ns, key)? {
        return Ok(RowLookup::Absent);
    }
    let Some(raw) = state.get(ns, key, MAX_PLUGIN_VALUE_BYTES)? else {
        return Ok(RowLookup::PresentInvalid);
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(v) if !v.is_null() => Ok(RowLookup::Present(v)),
        _ => Ok(RowLookup::PresentInvalid),
    }
}

/// Reads a renderer built-in plugin store (`opencode.global.dat`: `plugin.<id>.<key>`, falling
/// back to `extension.<id>.<key>` ONLY when the current row is strictly absent).
pub(super) fn read_renderer_plugin(
    state: &OfficialState<'_>,
    plugin_id: &str,
    key: &str,
) -> Result<Option<Value>, String> {
    let cur = format!("plugin.{plugin_id}.{key}");
    match lookup_row(state, "opencode.global.dat", &cur)? {
        RowLookup::Absent => {}
        other => return Ok(other.into_option()),
    }
    let leg = format!("extension.{plugin_id}.{key}");
    Ok(lookup_row(state, "opencode.global.dat", &leg)?.into_option())
}

/// Reads a main-process built-in plugin store (`state(name="plugin.<id>", key)`, falling back to
/// `"extension.<id>"` ONLY when the current row is strictly absent).
fn read_main_plugin_strict(state: &OfficialState<'_>, plugin_id: &str, key: &str) -> Result<RowLookup, String> {
    let cur_ns = format!("plugin.{plugin_id}");
    match lookup_row(state, &cur_ns, key)? {
        RowLookup::Absent => {}
        other => return Ok(other),
    }
    let leg_ns = format!("extension.{plugin_id}");
    lookup_row(state, &leg_ns, key)
}

/// Unwraps a legacy JSON value
fn unwrap_json_string(v: Value) -> Value {
    match v {
        Value::String(ref s) => serde_json::from_str::<Value>(s).unwrap_or(v),
        other => other,
    }
}

fn parse_bool_or_enabled(v: Value) -> Option<bool> {
    v.as_bool().or_else(|| v.get("enabled").and_then(Value::as_bool))
}

/// Collects all compatible built-in plugin stores (including SSH, WSL, `plugin.servers`, pairing,
/// browser preferences & site permissions, file open-in, review, and updater preferences).
pub(super) fn collect_plugin_prefs(
    state: &OfficialState<'_>,
    native_settings: &Value,
    raw_layout: Option<&Value>,
    raw_review_panel: Option<&Value>,
    raw_v3: Option<&Value>,
    budget: &mut usize,
) -> Result<Vec<(String, String, String)>, String> {
    let mut rows = Vec::new();
    let mut push = |ns: &str, key: &str, val: Value| {
        let text = val.to_string();
        if text.len() <= MAX_PLUGIN_VALUE_BYTES && text.len() <= *budget {
            *budget -= text.len();
            rows.push((ns.to_owned(), key.to_owned(), text));
        }
    };

    // 1. Saved SSH servers (`plugin.ssh/servers`, fallback `extension.ssh/servers`,
    //    then legacy `opencode.settings["ssh.servers"]`; `gui-plugins/src/ssh/main.ts:14-18`).
    let ssh_raw = match read_main_plugin_strict(state, "ssh", "servers")? {
        RowLookup::Present(v) => Some(v),
        RowLookup::PresentInvalid => None,
        RowLookup::Absent => native_settings.get("ssh.servers").cloned(),
    };
    if let Some(clean) = ssh_raw.and_then(sanitize_ssh_servers) {
        push("plugin.ssh", "servers", clean);
    }

    // 2. Saved WSL distros (`plugin.wsl/servers`, fallback `extension.wsl/servers`,
    //    then legacy `opencode.settings["wslServers"]`; `gui-plugins/src/wsl/main.ts:25-29`).
    let wsl_raw = match read_main_plugin_strict(state, "wsl", "servers")? {
        RowLookup::Present(v) => Some(v),
        RowLookup::PresentInvalid => None,
        RowLookup::Absent => native_settings.get("wslServers").cloned(),
    };
    if let Some(clean) = wsl_raw.and_then(sanitize_wsl_servers) {
        push("plugin.wsl", "servers", clean);
    }

    // 3. Last-known plugin server inventory (`opencode.global.dat`: `plugin.servers` -> `extension.servers`)
    //    so saved SSH/WSL servers render immediately on Frame 1 before their plugins finish probing
    //    (`crates/opencode-plugin-runtime/src/server_sources.rs:191-216`).
    let psrv_raw = match lookup_row(state, "opencode.global.dat", "plugin.servers")? {
        RowLookup::Absent => lookup_row(state, "opencode.global.dat", "extension.servers")?.into_option(),
        other => other.into_option(),
    };
    if let Some(clean) = psrv_raw.as_ref().and_then(sanitize_plugin_servers) {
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
        push("plugin.pairing", "keepScreenActive", json!(on));
    }
    if let Some(addr) = read_renderer_plugin(state, "pairing", "address")? {
        match addr.get("url") {
            Some(Value::Null) => push("plugin.pairing", "address", json!({ "url": null })),
            Some(Value::String(u)) => {
                if let Some(clean_url) = validate_pairing_address(u) {
                    push("plugin.pairing", "address", json!({ "url": clean_url }));
                }
            }
            _ => {}
        }
    }

    // 5. `plugin.file.app` (`{ app }`, fallback `open.app`) -> `plugin.file / openInApp` (JSON string)
    let open_app = read_renderer_plugin(state, "file", "app")?
        .and_then(|v| v.get("app").and_then(Value::as_str).map(str::to_owned))
        .or_else(|| {
            state
                .get("opencode.global.dat", "open.app", 1024)
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|v| v.get("app").and_then(Value::as_str).or_else(|| v.as_str()).map(str::to_owned))
        });
    if let Some(app) = open_app.filter(|a| ALLOWED_OPEN_IN_APPS.contains(&a.as_str())) {
        push("plugin.file", "openInApp", json!(app));
    }

    // 6. `plugin.review.diff` (fallback `layout.review.diffStyle`) -> `plugin.review / diff`
    let diff_style = read_renderer_plugin(state, "review", "diff")?
        .and_then(|v| v.get("diffStyle").and_then(Value::as_str).map(str::to_owned))
        .or_else(|| {
            raw_layout
                .and_then(|l| l.get("review"))
                .and_then(|r| r.get("diffStyle"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    if let Some(ds) = diff_style.filter(|s| matches!(s.as_str(), "unified" | "split")) {
        push("plugin.review", "diff", json!({ "diffStyle": ds }));
    }

    // 7. `plugin.review.panel` (fallback `review-panel-v2.expandMode`) -> `plugin.review / panel`
    let expand_mode = read_renderer_plugin(state, "review", "panel")?
        .and_then(|v| v.get("expandMode").and_then(Value::as_str).map(str::to_owned))
        .or_else(|| raw_review_panel.and_then(|r| r.get("expandMode")).and_then(Value::as_str).map(str::to_owned));
    if let Some(em) = expand_mode.filter(|s| matches!(s.as_str(), "expand" | "collapse")) {
        push("plugin.review", "panel", json!({ "expandMode": em }));
    }

    // 8. `plugin.updater`: releaseNotes, autoCheck, installOnQuit (never `ready` or `seen`)
    let rel_notes = read_renderer_plugin(state, "updater", "releaseNotes")?
        .and_then(|v| v.get("enabled").and_then(Value::as_bool))
        .or_else(|| raw_v3.and_then(|v| v.get("general")).and_then(|g| g.get("releaseNotes")).and_then(Value::as_bool));
    if let Some(on) = rel_notes {
        push("plugin.updater", "releaseNotes", json!({ "enabled": on }));
    }
    if let Some(on) = read_main_plugin_strict(state, "updater", "autoCheck")?.into_option().and_then(parse_bool_or_enabled) {
        push("plugin.updater", "autoCheck", json!({ "enabled": on }));
    }
    if let Some(on) = read_main_plugin_strict(state, "updater", "installOnQuit")?.into_option().and_then(parse_bool_or_enabled) {
        push("plugin.updater", "installOnQuit", json!({ "enabled": on }));
    }

    // 9. `plugin.browser`: preferences (`links`, `agentPages`, `advanced`, `remoteSignIns`) + `rune.sitePermissions`
    let mut browser_prefs = Map::new();
    if let Some(bp) = read_renderer_plugin(state, "browser", "preferences")?
        && let Some(obj) = bp.as_object()
    {
        for k in ["links", "agentPages", "advanced"] {
            if let Some(b) = obj.get(k).and_then(Value::as_bool) {
                browser_prefs.insert(k.into(), json!(b));
            }
        }
    }
    if let Some(on) = read_main_plugin_strict(state, "browser", "remote-sign-ins")?.into_option().and_then(parse_bool_or_enabled) {
        browser_prefs.insert("remoteSignIns".into(), json!(on));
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

fn sanitize_ssh_servers(raw: Value) -> Option<Value> {
    let v = unwrap_json_string(raw);
    let arr = v.as_array()?;
    let mut out = Vec::new();
    for item in arr.iter().take(MAX_SSH_SERVERS) {
        let Some(obj) = item.as_object() else { continue };
        let (Some(id), Some(target)) = (
            obj.get("id").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 256),
            obj.get("target").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 512),
        ) else {
            continue;
        };
        let name = obj.get("name").and_then(Value::as_str).filter(|s| s.len() <= 256).unwrap_or("");
        out.push(json!({ "id": id, "target": target, "name": name }));
    }
    (!out.is_empty()).then_some(Value::Array(out))
}

fn sanitize_wsl_servers(raw: Value) -> Option<Value> {
    let v = unwrap_json_string(raw);
    let list = v.get("servers").and_then(Value::as_array).or_else(|| v.as_array())?;
    let mut out = Vec::new();
    for item in list.iter().take(MAX_WSL_SERVERS) {
        let Some(obj) = item.as_object() else { continue };
        let Some(distro) = obj.get("distro").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 256) else {
            continue;
        };
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .map_or_else(|| format!("wsl:{distro}"), str::to_owned);
        out.push(json!({ "id": id, "distro": distro }));
    }
    (!out.is_empty()).then(|| json!({ "servers": out }))
}

fn sanitize_plugin_servers(v: &Value) -> Option<Value> {
    let obj = v.as_object()?;
    let mut out = Map::new();
    for (plugin_id, entry) in obj.iter().take(32) {
        if plugin_id.is_empty() || plugin_id.len() > 128 {
            continue;
        }
        let Some(em) = entry.as_object() else { continue };
        let Some(order) = em.get("order").and_then(|o| o.as_i64().or_else(|| o.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64))) else {
            continue;
        };
        let Some(arr) = em.get("servers").and_then(Value::as_array) else { continue };
        let mut servers = Vec::new();
        for s in arr.iter().take(256) {
            let Some(sm) = s.as_object() else { continue };
            let (Some(id), Some(name)) = (
                sm.get("id").and_then(Value::as_str).filter(|x| !x.is_empty() && x.len() <= 256),
                sm.get("name").and_then(Value::as_str).filter(|x| x.len() <= 256),
            ) else {
                continue;
            };
            let mut rec = Map::new();
            rec.insert("id".into(), json!(id));
            rec.insert("name".into(), json!(name));
            if let Some(label) = sm.get("label").and_then(Value::as_str).filter(|x| !x.is_empty() && x.len() <= 256) {
                rec.insert("label".into(), json!(label));
            }
            if let Some(listed) = sm.get("listed").and_then(Value::as_bool) {
                rec.insert("listed".into(), json!(listed));
            }
            servers.push(Value::Object(rec));
        }
        out.insert(plugin_id.clone(), json!({ "order": order, "servers": servers }));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Matches `plugins/pairing/init.js:49-65` (`remote.ts::parseAddress`): HTTPS only, no
/// username/password/query/fragment/whitespace/backslash, trailing slashes stripped.
fn validate_pairing_address(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none_or(str::is_empty)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let s = parsed.as_str().trim_end_matches('/').to_owned();
    (!s.is_empty()).then_some(s)
}

fn sanitize_site_permissions(v: &Value) -> Option<Value> {
    let arr = v.as_array()?;
    let mut out = Vec::new();
    for item in arr.iter().take(MAX_SITE_PERMS) {
        let Some(obj) = item.as_object() else { continue };
        let (Some(origin), Some(perm), Some(setting)) = (
            obj.get("origin").and_then(Value::as_str).and_then(canonical_persistable_origin),
            obj.get("permission").and_then(Value::as_str).filter(|p| ALLOWED_SITE_PERMISSIONS.contains(p)),
            obj.get("setting").and_then(Value::as_str).filter(|s| matches!(*s, "allow" | "block")),
        ) else {
            continue;
        };
        out.push(json!({ "origin": origin, "permission": perm, "setting": setting }));
    }
    (!out.is_empty()).then_some(Value::Array(out))
}

/// Matches Rune's persistence gate (`crates/browser-pane/src/prompts/store.rs:270-272`):
/// - Rejects `oc-preview:`, non-loopback `http:`, userinfo, query, fragment, backslash, and paths.
/// - Allows `https:` or loopback `http:` (`localhost`, `<label>.localhost`, `127.0.0.0/8`, `[::1]`).
/// - Returns canonical `origin.ascii_serialization()`.
fn canonical_persistable_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (parsed.path() != "/" && !parsed.path().is_empty())
        || trimmed.ends_with('/')
    {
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
                    || (d.len() > ".localhost".len() && d.to_ascii_lowercase().ends_with(".localhost") && !d.starts_with('.'))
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