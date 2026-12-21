//! The contribution registries the app's surfaces read: menu items and the app menu, link
//! handlers, code block actions, MCP tools and settings search. The ones read off the app's
//! state (MCP tools, which the MCP hub lists; code block actions, which markdown draws without
//! the app) are mirrored by [`sync`] whenever contributions change.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use opencode_kit::client_mcp::{McpCall, McpTool};
use opencode_plugin_runtime::contribs::Contrib;
use opencode_plugin_spec::McpToolSpec;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tx, icon, row};
use rustc_hash::FxHasher;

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
    /// plugin that leaves code actions, themes, or MCP tools untouched skips cloning specs,
    /// resolving themes, and taking write locks.
    static LAST_CODE_ACTIONS_FP: Cell<Option<u64>> = const { Cell::new(None) };
    static LAST_THEMES_FP: Cell<Option<u64>> = const { Cell::new(None) };
    static LAST_MCP_TOOLS_FP: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Marks plugin contributions dirty so the next poll mirrors code actions, themes, and MCP tools.
pub fn bump() {
    CONTRIB_EPOCH.set(CONTRIB_EPOCH.get().wrapping_add(1));
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
thread_local! {
    /// Set when [`sync`] sees plugin-contributed themes before `theme_catalog` installs the
    /// variant resolver hook, so `theme_split` replays [`sync`] once the chunk lands.
    static DEFERRED_THEMES: Cell<bool> = const { Cell::new(false) };
}

/// Re-runs [`sync`] once after `theme_catalog` installs the variant resolver hook if an earlier
/// sync deferred plugin-contributed themes.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn flush_deferred_themes(app: &App) {
    if DEFERRED_THEMES.get() && rune::Tracked::untracked(&app.plugins).boot.is_started() {
        DEFERRED_THEMES.set(false);
        sync(app);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn ensure_theme_resolver(_theme_n: usize) -> bool {
    true
}

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
fn ensure_theme_resolver(theme_n: usize) -> bool {
    if theme_n > 0 {
        opencode_plugin_runtime::theme::install_resolve_hook();
    }
    true
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn ensure_theme_resolver(theme_n: usize) -> bool {
    if theme_n > 0 && !opencode_plugin_runtime::theme::is_resolve_ready() {
        DEFERRED_THEMES.set(true);
        opencode_ui::themes::load();
        return false;
    }
    DEFERRED_THEMES.set(false);
    true
}

/// Clears the cached theme fingerprint when plugin themes are unregistered outside [`sync`]
/// (e.g. while stopping or sleeping a plugin) so the next `sync` re-registers any surviving
/// dormant/listed themes even when their specs are unchanged.
pub(crate) fn invalidate_themes() {
    LAST_THEMES_FP.set(None);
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

/// Streaming `std::io::Write` sink over [`FxHasher`] so `serde_json::to_writer` fingerprints
/// `#[non_exhaustive]` contract specs with zero intermediate buffer allocation while staying
/// automatically complete as `contract.json` adds fields.
struct HashWriter<'a>(&'a mut FxHasher);

impl Write for HashWriter<'_> {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Hasher::write(self.0, buf);
        Ok(buf.len())
    }

    #[inline]
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hash_serialized<T: serde::Serialize>(val: &T, h: &mut FxHasher) {
    let ok = serde_json::to_writer(HashWriter(h), val).is_ok();
    ok.hash(h);
    0xffu8.hash(h);
}

fn hash_mcp_tools(pid: &str, tools: &[Contrib<McpToolSpec>], h: &mut FxHasher, count: &mut usize) {
    for c in tools {
        *count += 1;
        (pid, c.key).hash(h);
        hash_serialized(&c.spec, h);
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
    let (mut code_h, mut code_n) = (FxHasher::default(), 0usize);
    let (mut theme_h, mut theme_n) = (FxHasher::default(), 0usize);
    let (mut mcp_h, mut mcp_n) = (FxHasher::default(), 0usize);
    for (_, p) in plugins.listed() {
        let contribs = p.half.contribs.borrow();
        let pid = p.manifest.id.as_str();
        for c in &contribs.code_block_actions {
            code_n += 1;
            (pid, c.key).hash(&mut code_h);
            hash_serialized(&c.spec, &mut code_h);
        }
        for c in &contribs.themes {
            theme_n += 1;
            (pid, c.key).hash(&mut theme_h);
            hash_serialized(&c.spec, &mut theme_h);
        }
        hash_mcp_tools(pid, &contribs.mcp_tools, &mut mcp_h, &mut mcp_n);
    }
    code_n.hash(&mut code_h);
    theme_n.hash(&mut theme_h);
    let code_fp = code_h.finish();
    let theme_fp = theme_h.finish();

    let _ = crate::plugin_host::app_half::each(|a| {
        hash_mcp_tools(&a.half.id, &a.half.contribs.borrow().mcp_tools, &mut mcp_h, &mut mcp_n);
        None::<()>
    });
    let _ = crate::plugin_host::dormant::each_app_half(|pid, c| {
        hash_mcp_tools(pid, &c.mcp_tools, &mut mcp_h, &mut mcp_n);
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
    if LAST_THEMES_FP.get() != Some(theme_fp) && ensure_theme_resolver(theme_n) {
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
/// `session` is the open or routed session handling the call (the caller may be a subagent).
pub fn mcp_call(app: &mut App, session: &str, call: McpCall, tx: &mut Tx) -> Option<McpCall> {
    let caller = call.session_id.as_deref().filter(|s| !s.is_empty()).unwrap_or(session);
    let directory = if call.directory.is_empty() {
        app.session(caller)
            .filter(|s| !s.directory.is_empty())
            .or_else(|| app.session(session))
            .map(|s| s.directory.clone())
            .unwrap_or_default()
    } else {
        call.directory.clone()
    };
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
                with_prefixed_key("code-action-", key, |k| row().key(k))
                    .role("button")
                    .label(a.label.clone())
                    .help(a.label.clone())
                    .help_above()
                    .size(24.0, 24.0)
                    .center()
                    .radius(6.0)
                    .hover(p.hover)
                    .press(p.pressed)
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

fn has_search_id(out: &[SearchEntry], seen: &mut Option<HashSet<String>>, id: &str) -> bool {
    match seen {
        Some(set) => set.contains(id),
        None if out.len() > 8 => {
            let set: HashSet<String> = out.iter().map(|o| o.id.clone()).collect();
            let found = set.contains(id);
            *seen = Some(set);
            found
        }
        None => out.iter().any(|o| o.id == id),
    }
}

/// The settings search index plugins add: the running ones' settings rows, and manifest fallback
/// entries for pages where the plugin has not published its own `settings_pages` entry list.
pub fn settings_search(app: &App) -> Vec<SearchEntry> {
    let mut out: Vec<SearchEntry> = Vec::new();
    let mut seen_ids: Option<HashSet<String>> = None;
    for lp in &app.plugins.list {
        let plugin_id = lp.manifest.id.as_str();
        let owner = lp.manifest.name.clone();
        let contribs = lp.half.contribs.borrow();
        if let Some(set) = &mut seen_ids {
            set.extend(contribs.settings.iter().map(|c| c.spec.id.clone()));
        }
        out.extend(contribs.settings.iter().map(|c| SearchEntry { owner: owner.clone(), page: "plugins".to_owned(), id: c.spec.id.clone(), title: c.spec.title.clone(), description: c.spec.description.clone().unwrap_or_default(), keywords: c.spec.keywords.clone().unwrap_or_default() }));
        let mut live_pages: Vec<String> = Vec::new();
        for sp in &contribs.settings_pages {
            let page = sp.spec.page.map(|p| p.as_str().to_owned()).unwrap_or_else(|| sp.key.to_owned());
            if let Some(entries) = &sp.spec.entries {
                live_pages.push(page.clone());
                for e in entries {
                    if include_search_entry(app, plugin_id, &e.id) && !has_search_id(&out, &mut seen_ids, &e.id) {
                        if let Some(set) = &mut seen_ids {
                            set.insert(e.id.clone());
                        }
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
        let start = out.len();
        let extra: Vec<SearchEntry> = lp
            .manifest
            .settings_search
            .iter()
            .filter(|e| {
                !live_pages.contains(&e.page)
                    && include_search_entry(app, plugin_id, &e.id)
                    && !has_search_id(&out, &mut seen_ids, &e.id)
            })
            .map(|e| SearchEntry {
                owner: owner.clone(),
                page: e.page.clone(),
                id: e.id.clone(),
                title: e.title.clone(),
                description: e.description.clone().unwrap_or_default(),
                keywords: e.keywords.clone().unwrap_or_default(),
            })
            .collect();
        out.extend(extra);
        if let Some(set) = &mut seen_ids {
            set.extend(out[start..].iter().map(|o| o.id.clone()));
        }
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
