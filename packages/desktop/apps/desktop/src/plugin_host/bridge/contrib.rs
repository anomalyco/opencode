//! The contribution registries the app's surfaces read: menu items and the app menu, link
//! handlers, code block actions, MCP tools and settings search. The ones read off the app's
//! state (MCP tools, which the MCP hub lists; code block actions, which markdown draws without
//! the app) are mirrored by [`sync`] whenever contributions change.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use opencode_kit::client_mcp::{McpCall, McpTool};
use opencode_plugin_runtime::contribs::Contrib;
use opencode_plugin_spec::{McpToolSpec, ThemePalette, ThemeSeeds, ThemeVariant};
use rune::{El, Tx, icon, row};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::icons::resolve;

struct CodeAction {
    key: &'static str,
    label: String,
    plugin: String,
    icon: String,
    languages: Vec<String>,
}

thread_local! {
    /// The plugins' code block actions, mirrored by `sync`.
    static CODE_ACTIONS: RefCell<Vec<CodeAction>> = const { RefCell::new(Vec::new()) };
    /// Bumped strictly when plugin contributions or listed states change (`Add*`, `Withdraw`,
    /// `adopt`, `stop`, `doze`, hot-reload) so `sync` skips unrelated `plugin_host::bump()` calls.
    /// Starts at 1 so a new window's `synced` (0) runs an initial sync once booted.
    static CONTRIB_EPOCH: Cell<u64> = const { Cell::new(1) };
    /// Per-slice contribution fingerprints mirrored on the last `sync` so waking/sleeping a
    /// plugin that leaves code actions, themes, or MCP tools untouched skips cloning, theme
    /// resolution, and write locks.
    static LAST_CODE_ACTIONS_FP: Cell<Option<u64>> = const { Cell::new(None) };
    static LAST_THEMES_FP: Cell<Option<u64>> = const { Cell::new(None) };
    static LAST_MCP_TOOLS_FP: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Marks plugin contributions dirty so the next poll mirrors code actions, themes, and MCP tools.
pub fn bump() {
    CONTRIB_EPOCH.set(CONTRIB_EPOCH.get().wrapping_add(1));
}

/// Current contribution epoch.
pub fn epoch() -> u64 {
    CONTRIB_EPOCH.get()
}

/// The plugins' MCP tools, mirrored by `sync` behind a shared immutable slice.
static MCP_TOOLS: Mutex<Option<Arc<[McpTool]>>> = Mutex::new(None);

fn empty_mcp_tools() -> Arc<[McpTool]> {
    static EMPTY: OnceLock<Arc<[McpTool]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::<[McpTool]>::from([])))
}

/// Bumped each time the plugins' MCP tools change.
static MCP_TOOLS_GENERATION: AtomicU64 = AtomicU64::new(0);

fn hash_json_value(v: &serde_json::Value, h: &mut impl Hasher) {
    match v {
        serde_json::Value::Null => 0u8.hash(h),
        serde_json::Value::Bool(b) => {
            1u8.hash(h);
            b.hash(h);
        }
        serde_json::Value::Number(n) => {
            2u8.hash(h);
            if let Some(i) = n.as_i64() {
                (0u8, i).hash(h);
            } else if let Some(u) = n.as_u64() {
                (1u8, u).hash(h);
            } else if let Some(f) = n.as_f64() {
                (2u8, f.to_bits()).hash(h);
            }
        }
        serde_json::Value::String(s) => {
            3u8.hash(h);
            s.hash(h);
        }
        serde_json::Value::Array(arr) => {
            4u8.hash(h);
            arr.len().hash(h);
            for item in arr {
                hash_json_value(item, h);
            }
        }
        serde_json::Value::Object(map) => {
            5u8.hash(h);
            map.len().hash(h);
            for (k, val) in map {
                k.hash(h);
                hash_json_value(val, h);
            }
        }
    }
}

fn hash_theme_seeds(s: &ThemeSeeds, h: &mut impl Hasher) {
    (
        s.neutral.as_str(),
        s.primary.as_str(),
        s.success.as_str(),
        s.warning.as_str(),
        s.error.as_str(),
        s.info.as_str(),
        s.interactive.as_str(),
        s.diff_add.as_str(),
        s.diff_delete.as_str(),
    )
        .hash(h);
}

fn hash_theme_palette(p: &ThemePalette, h: &mut impl Hasher) {
    (
        p.neutral.as_str(),
        p.ink.as_str(),
        p.primary.as_str(),
        p.success.as_str(),
        p.warning.as_str(),
        p.error.as_str(),
        p.info.as_str(),
        p.accent.as_deref(),
        p.interactive.as_deref(),
        p.diff_add.as_deref(),
        p.diff_delete.as_deref(),
    )
        .hash(h);
}

fn hash_theme_variant(v: &ThemeVariant, h: &mut impl Hasher) {
    match &v.seeds {
        Some(s) => {
            1u8.hash(h);
            hash_theme_seeds(s, h);
        }
        None => 0u8.hash(h),
    }
    match &v.palette {
        Some(p) => {
            1u8.hash(h);
            hash_theme_palette(p, h);
        }
        None => 0u8.hash(h),
    }
    v.overrides.hash(h);
    v.v2_overrides.hash(h);
}

fn hash_mcp_tools(tools: &[Contrib<McpToolSpec>], h: &mut impl Hasher, count: &mut usize) {
    for c in tools {
        *count += 1;
        (c.spec.name.as_str(), c.spec.description.as_str(), c.spec.input_schema.len()).hash(h);
        for (k, v) in &c.spec.input_schema {
            k.hash(h);
            hash_json_value(v, h);
        }
    }
}

/// Mirrors the plugins' code block actions, themes, and MCP tools, read off the app's state.
pub fn sync(app: &App) {
    // A window whose plugins never started (`--no-plugins`) has none to list, and mustn't empty
    // the lists the process's other windows share.
    let plugins = rune::Tracked::untracked(&app.plugins);
    if !plugins.boot.is_started() {
        return;
    }
    let (mut code_h, mut code_n) = (DefaultHasher::new(), 0usize);
    let (mut theme_h, mut theme_n) = (DefaultHasher::new(), 0usize);
    let (mut mcp_h, mut mcp_n) = (DefaultHasher::new(), 0usize);
    for (_, p) in plugins.listed() {
        let contribs = p.half.contribs.borrow();
        let pid = p.manifest.id.as_str();
        for c in &contribs.code_block_actions {
            code_n += 1;
            (c.key, pid, c.spec.title.as_str(), c.spec.icon.as_str(), c.spec.languages.as_slice())
                .hash(&mut code_h);
        }
        for c in &contribs.themes {
            theme_n += 1;
            (pid, c.spec.id.as_str(), c.spec.name.as_str()).hash(&mut theme_h);
            hash_theme_variant(&c.spec.light, &mut theme_h);
            hash_theme_variant(&c.spec.dark, &mut theme_h);
        }
        hash_mcp_tools(&contribs.mcp_tools, &mut mcp_h, &mut mcp_n);
    }
    code_n.hash(&mut code_h);
    theme_n.hash(&mut theme_h);
    let code_fp = code_h.finish();
    let theme_fp = theme_h.finish();

    let _ = crate::plugin_host::app_half::each(|a| {
        hash_mcp_tools(&a.half.contribs.borrow().mcp_tools, &mut mcp_h, &mut mcp_n);
        None::<()>
    });
    let _ = crate::plugin_host::dormant::each_app_half(|_, c| {
        hash_mcp_tools(&c.mcp_tools, &mut mcp_h, &mut mcp_n);
        None::<()>
    });
    mcp_n.hash(&mut mcp_h);
    let mcp_fp = mcp_h.finish();

    if LAST_CODE_ACTIONS_FP.get() != Some(code_fp) {
        let mut all = Vec::with_capacity(code_n);
        for (_, p) in plugins.listed() {
            for c in &p.half.contribs.borrow().code_block_actions {
                all.push(CodeAction {
                    key: c.key,
                    label: c.spec.title.clone(),
                    plugin: p.manifest.id.clone(),
                    icon: c.spec.icon.clone(),
                    languages: c.spec.languages.clone(),
                });
            }
        }
        CODE_ACTIONS.with(|a| *a.borrow_mut() = all);
        LAST_CODE_ACTIONS_FP.set(Some(code_fp));
    }
    if LAST_THEMES_FP.get() != Some(theme_fp) {
        let mut plugin_themes = Vec::with_capacity(theme_n);
        for (_, p) in plugins.listed() {
            for c in &p.half.contribs.borrow().themes {
                let id = format!("{}:{}", p.manifest.id, c.spec.id);
                let light = opencode_plugin_runtime::theme::resolve_theme_variant(&c.spec.light, false);
                let dark = opencode_plugin_runtime::theme::resolve_theme_variant(&c.spec.dark, true);
                plugin_themes.push((id, c.spec.name.clone(), [light, dark]));
            }
        }
        opencode_ui::themes::sync_plugin_themes(plugin_themes);
        LAST_THEMES_FP.set(Some(theme_fp));
    }
    if LAST_MCP_TOOLS_FP.get() != Some(mcp_fp) {
        let tools: Vec<McpTool> = {
            let _paused = rune::tracked::Paused::new();
            super::commands::mcp_tools(app)
                .into_iter()
                .map(|(name, description, schema)| McpTool::new(name, description, schema))
                .collect()
        };
        let old = {
            let Ok(mut t) = MCP_TOOLS.lock() else { return };
            if t.as_deref().unwrap_or(&[]) != tools.as_slice() {
                MCP_TOOLS_GENERATION.fetch_add(1, Ordering::Relaxed);
                t.replace(Arc::from(tools))
            } else {
                None
            }
        };
        drop(old);
        LAST_MCP_TOOLS_FP.set(Some(mcp_fp));
    }
}

/// The plugins' tools on the app's client MCP (`rune_mcp::tools::catalog`). Open connections
/// announce changes through `ClientMcp::set_tools` when `mcp_tools_generation` moves.
pub fn mcp_tools() -> Arc<[McpTool]> {
    MCP_TOOLS
        .lock()
        .ok()
        .and_then(|t| t.as_ref().map(Arc::clone))
        .unwrap_or_else(empty_mcp_tools)
}

/// Which list of plugin MCP tools `mcp_tools` returns: it changes when a plugin adds,
/// removes or reloads one.
pub fn mcp_tools_generation() -> u64 {
    MCP_TOOLS_GENERATION.load(Ordering::Relaxed)
}

/// Runs a plugin's MCP tool, or hands `call` back when no plugin has one by its name.
/// `session` is the session the call came from.
pub fn mcp_call(app: &mut App, session: &str, call: McpCall, tx: &mut Tx) -> Option<McpCall> {
    let directory = if call.directory.is_empty() { app.session(session).map(|s| s.directory.clone()).unwrap_or_default() } else { call.directory.clone() };
    super::commands::mcp_call(app, call, session, &directory, tx)
}

/// Follows `href` with the highest-priority plugin link handler that takes it; false when none
/// does.
pub fn open_link(app: &mut App, href: &str, tx: &mut Tx) -> bool {
    super::commands::open_link(app, href, tx)
}

/// Plugins' buttons for a code block's hover row, beside Copy (`TimelineHost::code_block_actions`).
pub fn code_block_actions(p: &Pal, language: Option<&str>, source: &str) -> Vec<El> {
    CODE_ACTIONS.with(|actions| {
        let actions = actions.borrow();
        let lang = language.unwrap_or_default();
        actions
            .iter()
            .filter(|a| a.languages.is_empty() || a.languages.iter().any(|l| l.eq_ignore_ascii_case(lang)))
            .map(|a| {
                let (key, code, lang) = (a.key, source.to_owned(), lang.to_owned());
                row()
                    .key(format!("code-action-{key}"))
                    .role("button")
                    .label(a.label.clone())
                    .help(a.label.clone())
                    .help_above()
                    .size(24.0, 24.0)
                    .center()
                    .radius(6.0)
                    .hover(p.hover)
                    .press(p.pressed)
                    .hover_motion(crate::view::INSTANT, crate::view::INSTANT)
                    .on_press(move |s: &mut App, tx: &mut Tx| super::commands::run_code_block_action(s, key, &code, &lang, tx))
                    .child(icon(resolve(&a.plugin, &a.icon), 16.0).color(p.icon_muted))
            })
            .collect()
    })
}

/// Runs menu item `key` (`<plugin>.<id>`) on `target` (a server's id for `server.row`).
pub fn run_menu_item(app: &mut App, key: &str, target: &str, tx: &mut Tx) {
    super::commands::run_menu_item(app, key, target, tx);
}

/// The `server.add` or `server.row` menu items, for Settings › Servers: `(key, title)`.
pub fn server_menu_items(app: &App, menu: &str) -> Vec<(&'static str, String)> {
    super::commands::menu_items(app, menu).into_iter().map(|(key, title, ..)| (key, title)).collect()
}

/// One plugin-contributed app menu item sorted by `order` with optional `after` placement hint.
#[derive(Clone, Debug)]
pub struct MenubarEntry {
    pub menu: &'static str,
    pub key: &'static str,
    pub title: String,
    pub enabled: bool,
    pub after: Option<String>,
    pub bind: Option<String>,
}

/// The app menu's plugin items, sorted by ascending `order`, wrapping dynamic `enabled`
/// predicates in `cx::enter(app, ...)` when `app` is available.
pub fn menubar_items_in(app: Option<&App>) -> Vec<MenubarEntry> {
    let mut items: Vec<_> = super::commands::menubar_items_in(app)
        .into_iter()
        .map(|row| (row.order, MenubarEntry { menu: menu_name(&row.menu), key: row.key, title: row.label, enabled: row.enabled, after: row.after, bind: row.bind }))
        .collect();
    items.sort_by_key(|(order, _)| *order);
    items.into_iter().map(|(_, entry)| entry).collect()
}

fn menu_name(target: &str) -> &'static str {
    match target {
        "file" => "file",
        "edit" => "edit",
        "view" => "view",
        "go" => "go",
        "window" => "window",
        // The app menu is macOS's alone (`desktop-menu.ts`): the in-window menu lists none of it.
        "app" => "app",
        _ => "help",
    }
}

/// Runs app menu item `key`; false when no plugin has it.
pub fn run_menubar(app: &mut App, key: &str, tx: &mut Tx) -> bool {
    super::commands::run_menubar(app, key, tx)
}

/// One row settings search can find.
#[derive(Clone, Debug)]
pub struct SearchEntry {
    /// The plugin's name.
    pub owner: String,
    /// The page it's on: a host page (`general`, `plugins`, `servers`) or the plugin's own.
    pub page: String,
    pub id: String,
    pub title: String,
    pub description: String,
    pub keywords: String,
}

fn include_search_entry(app: &App, plugin_id: &str, entry_id: &str) -> bool {
    !(plugin_id == "updater"
        && entry_id == "settings-install-on-quit"
        && !crate::updater::supports_install_on_quit(app))
}

/// The settings search index plugins add: the running ones' settings rows, and manifest fallback
/// entries for pages where the plugin has not published its own `settings_pages` entry list.
pub fn settings_search(app: &App) -> Vec<SearchEntry> {
    let mut out: Vec<SearchEntry> = Vec::new();
    for lp in &app.plugins.list {
        let plugin_id = lp.manifest.id.as_str();
        let owner = lp.manifest.name.clone();
        let contribs = lp.half.contribs.borrow();
        out.extend(contribs.settings.iter().map(|c| SearchEntry { owner: owner.clone(), page: "plugins".to_owned(), id: c.spec.id.clone(), title: c.spec.title.clone(), description: c.spec.description.clone().unwrap_or_default(), keywords: c.spec.keywords.clone().unwrap_or_default() }));
        let mut live_pages: Vec<String> = Vec::new();
        for sp in &contribs.settings_pages {
            let page = sp.spec.page.map(|p| p.as_str().to_owned()).unwrap_or_else(|| sp.key.to_owned());
            if let Some(entries) = &sp.spec.entries {
                live_pages.push(page.clone());
                for e in entries {
                    if include_search_entry(app, plugin_id, &e.id) && !out.iter().any(|o| o.id == e.id) {
                        out.push(SearchEntry {
                            owner: owner.clone(),
                            page: page.clone(),
                            id: e.id.clone(),
                            title: e.title.clone(),
                            description: e.description.clone().unwrap_or_default(),
                            keywords: e.keywords.clone().unwrap_or_default(),
                        });
                    }
                }
            }
        }
        drop(contribs);
        out.extend(
            lp.manifest
                .settings_search
                .iter()
                .filter(|e| {
                    !live_pages.contains(&e.page)
                        && include_search_entry(app, plugin_id, &e.id)
                        && !out.iter().any(|o| o.id == e.id)
                })
                .map(|e| SearchEntry {
                    owner: owner.clone(),
                    page: e.page.clone(),
                    id: e.id.clone(),
                    title: e.title.clone(),
                    description: e.description.clone().unwrap_or_default(),
                    keywords: e.keywords.clone().unwrap_or_default(),
                })
                .collect::<Vec<_>>(),
        );
    }
    out
}

/// `--plugin-index`: prints each plugin and what it added, the registries without a screen of
/// their own (settings search, servers and their menus, MCP tools) too, for checking a plugin
/// from the command line.
pub(crate) fn print_index(app: &App) {
    crate::plugin_host::print_index(app);
    for e in settings_search(app) {
        eprintln!("plugin index: settings search: {} › {} › {} ({}): {} [{}]", e.owner, e.page, e.title, e.id, e.description, e.keywords);
    }
    for s in super::servers::all(app) {
        eprintln!("plugin index: server: {} {} {} {}", s.key, s.rec.name, s.rec.state.as_str(), s.rec.url);
    }
    for menu in ["server.add", "server.row"] {
        for (key, title) in server_menu_items(app, menu) {
            eprintln!("plugin index: {menu} menu item: {key} {title}");
        }
    }
    for tool in mcp_tools().iter() {
        eprintln!("plugin index: MCP tool: {} – {}", tool.name, tool.description);
    }
}
