//! Session-scoped `focus_tab` MCP tool: lists or displays an already-open tab in the calling
//! session's side panel or bottom dock without stealing keyboard focus or waking dormant plugins.

use opencode_feature_workspace_tools::rune_mcp::SESSION_NOT_OPEN_ERROR;
use opencode_kit::client_mcp::{McpResult, McpTool};
use rune::{Tracked, Tx};
use rustc_hash::FxHashMap;
use serde_json::{Map, Value, json};

use crate::App;
use crate::panels::tabs::{session_pane_tab, session_tab_pane};
use crate::panels::{
    PanelSessionCtx, PanelTabDesc, PanelsHost, SIDE, SessionPane, SessionTabs,
    peek_resolved_side_region, split_panel_key,
};

const DESCRIPTION: &str = "Focus and display an existing open tab in this session's OpenCode (Rune) side panel or dock (in-app browser and browse tabs, files, diffs, terminal, or other panels), opening the pane to show it if closed. Does not open new URLs or focus external browser windows; use browse to open or drive web pages. Call with listOnly: true to list open tabs without switching.";

const SCHEMA: &str = r#"{"type":"object","properties":{"key":{"type":"string","description":"Exact tab key returned by focus_tab (for example a browser, file, diff, or terminal tab key)."},"query":{"type":"string","description":"Case-insensitive match against a tab's title, URL (for in-app browser tabs), file path, or key."},"kind":{"type":"string","description":"Optional filter by tab kind: \"browser\", \"file\", \"diff\", \"terminal\", or another panel id or kind prefix."},"listOnly":{"type":"boolean","description":"When true, return this session's open tabs without changing focus or opening the pane (default false)."}},"additionalProperties":false}"#;

const EXTERNAL_BROWSER_NOTE: &str =
    " External browser tabs cannot be focused from rune; use browse to open a page in-app.";

pub(super) fn tool() -> McpTool {
    McpTool::new("focus_tab", DESCRIPTION, super::schema(SCHEMA))
}

struct TabEntry {
    key: String,
    plugin: String,
    kind: String,
    title: String,
    url: Option<String>,
    path: Option<String>,
    pane: SessionPane,
    active: bool,
}

impl TabEntry {
    fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(7);
        obj.insert("key".into(), Value::String(self.key.clone()));
        obj.insert("kind".into(), Value::String(self.kind.clone()));
        obj.insert("title".into(), Value::String(self.title.clone()));
        if let Some(url) = &self.url {
            obj.insert("url".into(), Value::String(url.clone()));
        }
        if let Some(path) = &self.path {
            obj.insert("path".into(), Value::String(path.clone()));
        }
        obj.insert("pane".into(), Value::String(self.pane.name().to_owned()));
        obj.insert("active".into(), Value::Bool(self.active));
        Value::Object(obj)
    }

    fn matches_kind(&self, want: &str) -> bool {
        if want == "diff" || want == "review" {
            return self.kind == "diff" || self.plugin == "review" || self.plugin == "diff";
        }
        self.kind.eq_ignore_ascii_case(want) || self.plugin.eq_ignore_ascii_case(want)
    }

    fn matches_query(&self, q_lower: &str, q_url: &str) -> bool {
        if contains_folded(&self.key, q_lower) || contains_folded(&self.title, q_lower) {
            return true;
        }
        if self.path.as_deref().is_some_and(|p| contains_folded(p, q_lower)) {
            return true;
        }
        if let Some(url) = &self.url {
            let folded = url.to_lowercase();
            if folded.contains(q_lower) {
                return true;
            }
            if !q_url.is_empty() && trim_trailing_slash(&folded).contains(q_url) {
                return true;
            }
        }
        false
    }

    fn matches_exact(&self, q_lower: &str, q_url: &str) -> bool {
        if eq_folded(&self.key, q_lower) || eq_folded(&self.title, q_lower) {
            return true;
        }
        if self.path.as_deref().is_some_and(|p| {
            let folded = p.to_lowercase();
            folded == q_lower || (!q_url.is_empty() && trim_trailing_slash(&folded) == q_url)
        }) {
            return true;
        }
        self.url.as_deref().is_some_and(|u| {
            !q_url.is_empty() && trim_trailing_slash(&u.to_lowercase()) == q_url
        })
    }
}

struct Snapshot {
    tabs: Vec<TabEntry>,
    session_active: Option<String>,
    side_open: bool,
    bottom_open: bool,
}

impl Snapshot {
    fn any_pane_open(&self) -> bool {
        let has_bottom = self.tabs.iter().any(|t| t.pane == SessionPane::Bottom);
        self.side_open || (self.bottom_open && has_bottom)
    }

    fn pane_open(&self, pane: SessionPane) -> bool {
        match pane {
            SessionPane::Side | SessionPane::Split => self.side_open,
            SessionPane::Bottom => self.bottom_open,
        }
    }

    fn tabs_json(&self) -> Value {
        Value::Array(self.tabs.iter().map(TabEntry::to_json).collect())
    }
}

pub(super) fn call(app: &mut App, session_id: &str, arguments: &Value, tx: &mut Tx) -> McpResult {
    if session_id.is_empty() {
        return McpResult::error(SESSION_NOT_OPEN_ERROR);
    }
    let root = app.panel_root(session_id).to_owned();
    let active_server = crate::servers::runtime::active(app);
    let is_foreground = app.panel_session_id() == Some(root.as_str());
    let is_open_tab = Tracked::untracked(&app.tabs)
        .iter()
        .any(|t| t.server == *active_server && (t.id == root || t.id == session_id));
    if !is_foreground && !is_open_tab {
        return McpResult::error(SESSION_NOT_OPEN_ERROR);
    }

    let list_only = arguments.get("listOnly").and_then(Value::as_bool).unwrap_or(false);
    let key = super::text(arguments, "key");
    let query = super::text(arguments, "query");
    let kind = super::text(arguments, "kind").map(|k| k.to_ascii_lowercase());

    let snap = collect_snapshot(app, &root, session_id);
    if list_only {
        return McpResult::json(json!({
            "focused": null,
            "paneOpen": snap.any_pane_open(),
            "tabs": snap.tabs_json(),
        }));
    }
    if snap.tabs.is_empty() {
        return McpResult::json(json!({
            "focused": null,
            "paneOpen": snap.any_pane_open(),
            "reason": "no_tabs",
            "message": format!("No tabs are open in this session's side panel or dock.{EXTERNAL_BROWSER_NOTE}"),
            "tabs": [],
        }));
    }

    let chosen = match select_tab(&snap, key.as_deref(), kind.as_deref(), query.as_deref()) {
        Ok(idx) => idx,
        Err(result) => return *result,
    };
    let target_key = snap.tabs[chosen].key.clone();
    let target_pane = snap.tabs[chosen].pane;

    reveal_tab(app, session_id, &target_key, target_pane, is_foreground, tx);

    let after = collect_snapshot(app, &root, session_id);
    let focused = after
        .tabs
        .iter()
        .find(|t| t.key == target_key)
        .map(TabEntry::to_json)
        .unwrap_or(Value::Null);
    let actual_pane = after
        .tabs
        .iter()
        .find(|t| t.key == target_key)
        .map_or(target_pane, |t| t.pane);
    McpResult::json(json!({
        "focused": focused,
        "paneOpen": after.pane_open(actual_pane),
        "tabs": after.tabs_json(),
    }))
}

fn select_tab(
    snap: &Snapshot,
    key: Option<&str>,
    kind: Option<&str>,
    query: Option<&str>,
) -> Result<usize, Box<McpResult>> {
    if let Some(key) = key {
        if let Some(idx) = snap.tabs.iter().position(|t| t.key == key) {
            return Ok(idx);
        }
        return Err(Box::new(not_found(snap, format!("No open tab has key {key:?}."))));
    }

    let candidates: Vec<usize> = snap
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, t)| kind.is_none_or(|want| t.matches_kind(want)))
        .map(|(i, _)| i)
        .collect();

    let Some(query) = query else {
        if candidates.is_empty() {
            let want = kind.unwrap_or_default();
            let note = if want == "browser" { EXTERNAL_BROWSER_NOTE } else { "" };
            return Err(Box::new(not_found(snap, format!("No open tab matches kind {want:?}.{note}"))));
        }
        return Ok(pick_default(snap, &candidates));
    };

    let q_lower = query.to_lowercase();
    let q_url = trim_trailing_slash(&q_lower);
    let matched: Vec<usize> = candidates
        .into_iter()
        .filter(|&i| snap.tabs[i].matches_query(&q_lower, q_url))
        .collect();

    if matched.is_empty() {
        let note = if kind == Some("browser") || looks_like_url(query) {
            EXTERNAL_BROWSER_NOTE
        } else {
            ""
        };
        let msg = match kind {
            Some(want) => format!("No open {want:?} tab matches {query:?}.{note}"),
            None => format!("No open tab matches {query:?}.{note}"),
        };
        return Err(Box::new(not_found(snap, msg)));
    }
    if matched.len() == 1 {
        return Ok(matched[0]);
    }

    let exact: Vec<usize> = matched
        .iter()
        .copied()
        .filter(|&i| snap.tabs[i].matches_exact(&q_lower, q_url))
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0]);
    }
    let ambiguous = if exact.is_empty() { matched } else { exact };
    let matches_json = Value::Array(ambiguous.iter().map(|&i| snap.tabs[i].to_json()).collect());
    Err(Box::new(McpResult::json(json!({
        "focused": null,
        "paneOpen": snap.any_pane_open(),
        "reason": "ambiguous",
        "ambiguous": true,
        "message": format!("Multiple open tabs match {query:?}. Pass an exact key from matches."),
        "matches": matches_json,
        "tabs": snap.tabs_json(),
    }))))
}

fn pick_default(snap: &Snapshot, candidates: &[usize]) -> usize {
    if let Some(active_key) = snap.session_active.as_deref()
        && let Some(&idx) = candidates.iter().find(|&&i| snap.tabs[i].key == active_key)
    {
        return idx;
    }
    if let Some(&idx) = candidates.iter().find(|&&i| snap.tabs[i].active) {
        return idx;
    }
    candidates[candidates.len() - 1]
}

fn not_found(snap: &Snapshot, message: String) -> McpResult {
    McpResult::json(json!({
        "focused": null,
        "paneOpen": snap.any_pane_open(),
        "reason": "not_found",
        "message": message,
        "tabs": snap.tabs_json(),
    }))
}

fn reveal_tab(
    app: &mut App,
    session_id: &str,
    target_key: &str,
    target_pane: SessionPane,
    is_foreground: bool,
    tx: &mut Tx,
) {
    let run = |app: &mut App| {
        crate::panels::keeping_keyboard(app, |s| {
            s.show_side_tab(session_id, target_key, Some(target_pane));
        });
        #[cfg(not(target_arch = "wasm32"))]
        if is_foreground
            && let Some((plugin, id)) = split_panel_key(target_key)
            && plugin == crate::surfaces::browser::PLUGIN
            && let Ok(tab_id) = id.parse::<u64>()
        {
            if app
                .workspace_panes
                .browser
                .host
                .tab(tab_id)
                .is_some_and(|t| t.residency().is_hibernated())
            {
                app.wake_browser_tab(tab_id, false);
            }
            app.workspace_panes.browser.host.focus_tab(tab_id);
        }
    };
    if is_foreground {
        crate::panels::show_pane_tab(app, tx, run);
        return;
    }
    run(app);
}

/// Collects `root`'s open tabs using cached strip state, native browser/file metadata, and
/// already-running panel providers only (never waking dormant plugin VMs).
fn collect_snapshot(app: &App, root: &str, view_session: &str) -> Snapshot {
    let side = app.kernel.slots.untracked(&SIDE);
    let stored_state = side.sessions.get(root);
    let stored = match stored_state {
        Some(st) => &st.tab_state.tabs,
        None => SessionTabs::empty(),
    };
    let side_open = crate::panels::state::session_side_open(app, root);
    let bottom_open = stored_state.is_some_and(|st| st.bottom_open);
    let cached = peek_resolved_side_region(side).filter(|r| r.session_id == root);

    let mut descs: FxHashMap<String, PanelTabDesc> = FxHashMap::default();
    let mut ordered: Vec<(String, SessionPane)> = Vec::with_capacity(stored.all.len());
    if let Some(region) = &cached {
        for entry in &region.strip {
            if entry.tab.pinned && !entry.tab.hidden && app.side_tab_on_active_server(&entry.key) {
                ordered.push((entry.key.clone(), SessionPane::Side));
            }
            descs.insert(entry.key.clone(), entry.tab.clone());
        }
    }

    let mut missing_by_plugin: FxHashMap<String, Vec<String>> = FxHashMap::default();
    for key in &stored.all {
        if !app.side_tab_on_active_server(key) || ordered.iter().any(|(k, _)| k == key) {
            continue;
        }
        ordered.push((key.clone(), session_tab_pane(stored, key)));
        if descs.contains_key(key) {
            continue;
        }
        if let Some((plugin, id)) = split_panel_key(key) {
            #[cfg(not(target_arch = "wasm32"))]
            if plugin == crate::surfaces::browser::PLUGIN {
                continue;
            }
            missing_by_plugin.entry(plugin.to_owned()).or_default().push(id.to_owned());
        }
    }

    if !missing_by_plugin.is_empty() {
        let directory = PanelsHost::session_directory(app, view_session)
            .or_else(|| PanelsHost::session_directory(app, root))
            .unwrap_or_default();
        let project_id = PanelsHost::session_project_id_str(app, view_session)
            .filter(|p| !p.is_empty())
            .or_else(|| PanelsHost::session_project_id_str(app, root).filter(|p| !p.is_empty()))
            .unwrap_or_default();
        // `panel_list` inspects only already-running plugin VMs and native providers.
        for provider in PanelsHost::panel_providers(app) {
            let Some(open_ids) = missing_by_plugin.get(provider.plugin) else {
                continue;
            };
            let ctx = PanelSessionCtx {
                plugin: provider.plugin,
                session_id: view_session,
                directory,
                project_id,
                open_ids,
            };
            for tab in PanelsHost::panel_list(app, &ctx) {
                descs.insert(crate::panels::panel_key(provider.plugin, &tab.id), tab);
            }
        }
    }

    let mut tabs = Vec::with_capacity(ordered.len());
    for (key, pane) in ordered {
        let desc = descs.get(&key);
        if desc.is_some_and(|d| d.hidden) {
            continue;
        }
        let active = session_pane_tab(stored, pane) == Some(key.as_str());
        tabs.push(build_entry(app, key, pane, active, desc));
    }

    Snapshot {
        tabs,
        session_active: stored.active.clone(),
        side_open,
        bottom_open,
    }
}

fn build_entry(
    app: &App,
    key: String,
    pane: SessionPane,
    active: bool,
    desc: Option<&PanelTabDesc>,
) -> TabEntry {
    #[cfg(target_arch = "wasm32")]
    let _ = app;
    let (plugin, id) = split_panel_key(&key).unwrap_or((key.as_str(), ""));
    let plugin_owned = plugin.to_owned();
    let kind = if plugin == "review" { "diff".to_owned() } else { plugin.to_owned() };
    let desc_title = desc.map(|d| d.title.trim()).filter(|t| !t.is_empty());

    #[cfg(not(target_arch = "wasm32"))]
    if plugin == crate::surfaces::browser::PLUGIN {
        let (title, url) = browser_meta(app, id, desc_title);
        return TabEntry { key, plugin: plugin_owned, kind, title, url, path: None, pane, active };
    }

    let path = desc
        .and_then(|d| d.file.clone())
        .or_else(|| (plugin == "file").then(|| crate::files::data::file_tab_path(id)).flatten());
    let title = match desc_title {
        Some(t) => t.to_owned(),
        None => fallback_title(plugin, id, path.as_deref()),
    };
    TabEntry { key, plugin: plugin_owned, kind, title, url: None, path, pane, active }
}

fn fallback_title(plugin: &str, id: &str, path: Option<&str>) -> String {
    if let Some(path) = path {
        let base = opencode_kit::path::basename(path);
        if !base.is_empty() {
            return base.to_owned();
        }
    }
    match plugin {
        "file" if id == crate::files::data::OPEN_TAB_ID => "Open file".to_owned(),
        "review" => "Changes".to_owned(),
        "terminal" => "Terminal".to_owned(),
        _ if !id.is_empty() => id.to_owned(),
        _ => plugin.to_owned(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn browser_meta(app: &App, id: &str, cached_title: Option<&str>) -> (String, Option<String>) {
    let Some((tab_id, tab)) = id
        .parse::<u64>()
        .ok()
        .and_then(|tab_id| app.workspace_panes.browser.host.tab(tab_id).map(|tab| (tab_id, tab)))
    else {
        let title = cached_title
            .filter(|t| !contains_preview_scheme(t))
            .map_or_else(|| opencode_i18n::t!("plugin.browser.tab.title").into(), str::to_owned);
        return (title, None);
    };
    let url = browser_display_url(tab);
    if app.browser_tab_unnamed(tab_id) {
        return (opencode_i18n::t!("plugin.browser.tab.new").into(), url);
    }
    let raw_title = tab.title.trim();
    if !raw_title.is_empty() && raw_title != "New tab" && !contains_preview_scheme(raw_title) {
        return (raw_title.to_owned(), url);
    }
    if let Some(title) = cached_title.filter(|t| !contains_preview_scheme(t)) {
        return (title.to_owned(), url);
    }
    if let Some(display) = &url {
        return (display.clone(), url);
    }
    (opencode_i18n::t!("plugin.browser.tab.new").into(), None)
}

/// Returns the user-facing URL for a browser tab, never exposing raw `oc-preview://` grant URLs.
#[cfg(not(target_arch = "wasm32"))]
fn browser_display_url(tab: &browser_pane::BrowserTab) -> Option<String> {
    let trimmed = tab.url.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("about:blank")
        || browser_pane::policy::preview::is_preview_scheme(trimmed)
    {
        return tab
            .preview_spec
            .as_ref()
            .map(crate::surfaces::browser::preview::preview_spec_display_url);
    }
    Some(trimmed.to_owned())
}

#[cfg(not(target_arch = "wasm32"))]
fn contains_preview_scheme(text: &str) -> bool {
    text.as_bytes().windows(11).any(|w| w.eq_ignore_ascii_case(b"oc-preview:"))
}

fn trim_trailing_slash(s: &str) -> &str {
    s.trim_end_matches('/')
}

fn contains_folded(haystack: &str, needle_lower: &str) -> bool {
    haystack.to_lowercase().contains(needle_lower)
}

fn eq_folded(a: &str, b_lower: &str) -> bool {
    a.to_lowercase() == b_lower
}

fn looks_like_url(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    lower.contains("://") || lower.starts_with("localhost:") || lower.starts_with("127.0.0.1:")
}
