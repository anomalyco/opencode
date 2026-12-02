//! Luau plugins' commands (palette, keybinds, `/slash`, Settings › Shortcuts by their
//! `section`), menu items, link handlers, code block actions, MCP tools and app menu items, and
//! running their functions in a task with the app in reach.

use mlua::{Function, IntoLuaMulti};
use opencode_kit::client_mcp::{McpCall, McpResult};
use rune::{KeyEvent, Keybind, Tx};
use rune_luau::Data;

use super::cx;
use crate::App;
use crate::keymap::Section;
use crate::plugin_host::icons::intern;
use crate::plugin_host::services::{self, map};
use crate::plugin_host::{app_half, dormant, panels, plugin};

/// Runs `f(args)` of plugin `i` as a task, then carries out what it asked for.
pub fn spawn(app: &mut App, i: usize, f: &Function, args: impl IntoLuaMulti, tx: &mut Tx) {
    let Some(script) = app.plugins.list.get(i).and_then(|p| p.adopted_script()) else { return };
    cx::enter(app, || script.spawn_fn(f, args, Some(&mut *tx)).ok());
    super::requests::carry_out(app, tx);
}

/// One Luau command as the app lists it.
pub struct Cmd {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub slash: Option<&'static str>,
    pub slash_args: bool,
    pub keybind: Option<Keybind>,
    pub order: Option<i64>,
    pub section: Option<Section>,
    pub hidden: bool,
    /// `follows`: the command whose keybind it shares.
    pub follows: Option<&'static str>,
    /// Among the palette's opening rows (`featured`, `palette.ts:160-165`).
    pub featured: bool,
    pub editable: bool,
    pub needs_session: bool,
    pub enabled: bool,
}

/// Every Luau command, offered here or not.
pub fn all(app: &App) -> Vec<Cmd> {
    let listed: Vec<_> = app
        .plugins
        .listed()
        .flat_map(|(i, p)| p.half.contribs.borrow().commands.iter().map(|c| (i, c.key, c.spec.clone(), c.f("enabled").cloned(), c.f("hidden").cloned())).collect::<Vec<_>>())
        .collect();
    listed
        .into_iter()
        .map(|(i, key, s, enabled, hidden)| Cmd {
            id: key,
            title: intern(&s.title),
            description: intern(s.description.as_deref().unwrap_or_default()),
            slash: s.slash.as_ref().map(|sl| intern(sl.name.trim_start_matches('/'))),
            slash_args: s.slash.as_ref().is_some_and(|sl| sl.arguments == Some(true)),
            keybind: s.bind.as_deref().and_then(|b| b.parse::<Keybind>().ok()).filter(|k| !k.chords().is_empty()),
            order: s.order,
            section: s.section.map(section),
            hidden: flag(app, i, key, "hidden", hidden.as_ref(), s.hidden, false),
            follows: s.follows.as_deref().map(intern),
            featured: s.featured == Some(true),
            editable: s.editable == Some(true),
            needs_session: s.requires_session == Some(true),
            enabled: flag(app, i, key, "enabled", enabled.as_ref(), s.enabled, true),
        })
        .collect()
}

/// Command `key`'s flag `name` (`enabled`, `hidden`): its function's answer ([`cx::answer`]),
/// else its value, else `default`.
fn flag(app: &App, i: usize, key: &str, name: &str, f: Option<&Function>, value: Option<bool>, default: bool) -> bool {
    let (Some(f), Some(script)) = (f, app.plugins.list[i].adopted_script()) else { return value.unwrap_or(default) };
    let answer = cx::answer(app, app.plugins.list[i].half.surface_version(Some(script)), format!("command:{key}:{name}"), || script.eval_fn::<bool>(f, ()).map_or(Data::Nil, Data::Bool));
    match answer {
        Data::Bool(b) => b,
        _ => default,
    }
}

pub fn section(s: opencode_plugin_spec::CommandSection) -> Section {
    use opencode_plugin_spec::CommandSection as C;
    match s {
        C::General => Section::General,
        C::Session => Section::Session,
        C::Navigation => Section::Navigation,
        C::Model => Section::Models,
        C::Terminal => Section::Terminal,
        C::Prompt => Section::Prompt,
    }
}

/// Whether a command is offered now.
pub fn offered(app: &App, c: &Cmd) -> bool {
    c.enabled && (!c.needs_session || app.active_session_id().is_some())
}

/// Runs Luau command `id` with `input`; false when there is none, it is off, or it declined
/// (returned `false` before its first yield).
pub fn run(app: &mut App, id: &str, input: Option<&str>, tx: &mut Tx) -> bool {
    crate::plugin_host::runtime::boot::adopt_later_kinds(app, &["Command"]);
    dormant::wake_owners(app, |c| c.commands.iter().any(|c| c.key == id));
    if !all(app).iter().any(|c| c.id == id && offered(app, c)) {
        return false;
    }
    let Some((i, f)) = app.plugins.running().find_map(|(i, p)| Some((i, p.half.contribs.borrow().commands.iter().find(|c| c.key == id)?.f("run")?.clone()))) else {
        return false;
    };
    let Some(script) = app.plugins.list[i].adopted_script() else { return false };
    let Some(Ok(wrap)) = script.with_lua(|lua| wrapper(lua, "opencode.command", COMMAND)) else { return false };
    struct RestoreDeclined(bool);
    impl Drop for RestoreDeclined {
        fn drop(&mut self) {
            DECLINED.set(self.0);
        }
    }
    let restore = RestoreDeclined(DECLINED.replace(false));
    cx::enter(app, || script.spawn_fn(&wrap, (f, input.map(str::to_owned)), Some(&mut *tx)).ok());
    let declined = DECLINED.get();
    drop(restore);
    super::requests::carry_out(app, tx);
    !declined
}

thread_local! {
    /// The command that just ran returned `false` before its first yield.
    static DECLINED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs a command and notes whether it declined: its answer before it first yields.
const COMMAND: &str = r#"
local declined = ...
return function(f, input)
    local answer = f(input)
    if answer == false then
        declined()
    end
end
"#;

/// Runs an MCP tool's `call` and answers the call with what it returns or raises, whenever
/// that is, recording the coroutine's target `sessionId` and original calling `callerId` in the VM
/// registry while it runs.
const TOOL: &str = r#"
local finish, sessions, callers = ...
return function(f, id, args, context, callerId)
    local th = coroutine.running()
    local target = if type(context) == "table" and type(context.sessionId) == "string" then context.sessionId else false
    sessions[th] = target
    callers[th] = if type(callerId) == "string" then callerId else target
    local ok, value = pcall(f, args, context)
    sessions[th] = nil
    callers[th] = nil
    finish(id, ok, value)
end
"#;

#[cfg(not(target_arch = "wasm32"))]
fn read_tool_registry(lua: &mlua::Lua, key: &str) -> (Option<Option<String>>, Vec<String>) {
    let Ok(Some(tbl)) = lua.named_registry_value::<Option<mlua::Table>>(key) else {
        return (None, Vec::new());
    };
    let current = match tbl.raw_get::<mlua::Value>(lua.current_thread()) {
        Ok(mlua::Value::String(s)) => Some(Some(s.to_string_lossy())),
        Ok(mlua::Value::Boolean(false)) => Some(None),
        _ => None,
    };
    let in_flight = tbl
        .pairs::<mlua::Value, mlua::Value>()
        .flatten()
        .filter_map(|(_, v)| match v {
            mlua::Value::String(s) => Some(s.to_string_lossy()),
            _ => None,
        })
        .collect();
    (current, in_flight)
}

/// Target session scope for the running Luau coroutine: `(Some(sid), _)` inside an MCP tool call,
/// else `(None, in_flight)` with any in-flight MCP tool target session IDs in this VM.
#[cfg(not(target_arch = "wasm32"))]
pub fn current_tool_scope(lua: &mlua::Lua) -> (Option<Option<String>>, Vec<String>) {
    read_tool_registry(lua, "opencode.tool.sessions")
}

/// Original calling MCP session ID (which may be a child subagent of the target tab) for the
/// running Luau coroutine, used for per-session `experimental.browser` suppression checks.
#[cfg(not(target_arch = "wasm32"))]
pub fn current_tool_caller(lua: &mlua::Lua) -> (Option<Option<String>>, Vec<String>) {
    read_tool_registry(lua, "opencode.tool.callers")
}

/// The VM's `source` wrapper, made once and kept under `name` in its registry.
fn wrapper(lua: &mlua::Lua, name: &str, source: &str) -> mlua::Result<Function> {
    if let Some(f) = lua.named_registry_value::<Option<Function>>(name)? {
        return Ok(f);
    }
    let f: Function = if source == COMMAND {
        let host = lua.create_function(|_, ()| {
            DECLINED.set(true);
            Ok(())
        })?;
        lua.load(source).set_name(format!("={name}")).call(host)?
    } else {
        let host = lua.create_function(|lua, (id, ok, value): (u64, bool, mlua::Value)| {
            let Some((call, _)) = cx::with_app(|app| app.plugins.mcp_calls.borrow_mut().remove(&id)).flatten() else { return Ok(()) };
            call.respond(tool_result(lua, ok, value));
            Ok(())
        })?;
        let make_weak = || -> mlua::Result<mlua::Table> {
            let tbl = lua.create_table()?;
            let meta = lua.create_table()?;
            meta.raw_set("__mode", "k")?;
            tbl.set_metatable(Some(meta))?;
            Ok(tbl)
        };
        let sessions = make_weak()?;
        let callers = make_weak()?;
        lua.set_named_registry_value("opencode.tool.sessions", &sessions)?;
        lua.set_named_registry_value("opencode.tool.callers", &callers)?;
        lua.load(source).set_name(format!("={name}")).call((host, sessions, callers))?
    };
    lua.set_named_registry_value(name, &f)?;
    Ok(f)
}

/// What a tool's task ended with, as an MCP result: its error, an `McpImage`, its text, or its
/// value as JSON.
fn tool_result(lua: &mlua::Lua, ok: bool, value: mlua::Value) -> McpResult {
    use mlua::FromLua;
    if !ok {
        return McpResult::error(value.to_string().unwrap_or_else(|_| "The tool failed".to_owned()));
    }
    if let mlua::Value::String(s) = &value {
        return McpResult::text(s.to_string_lossy());
    }
    let data = Data::from_lua(value, lua).unwrap_or(Data::Nil);
    if let (Some(text), Some(image), Some(mime)) = (data.get("text").as_str(), data.get("image").as_str(), data.get("mimeType").as_str()) {
        return McpResult::with_image(text, image, mime);
    }
    McpResult::json(data.to_json())
}

/// How long an MCP tool's task may run before its call fails.
const TOOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Explicit timer-arming state for MCP call timeout wakes so each deadline is armed once.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum McpWake {
    #[default]
    Idle,
    Armed(rune::time::Instant),
}

thread_local! {
    static MCP_WAKE: std::cell::Cell<McpWake> = const { std::cell::Cell::new(McpWake::Idle) };
}

/// Answers the MCP calls whose tools ran past their time, and asks for a wake at the next
/// deadline; true when one was answered.
pub fn expire_calls(app: &mut App, tx: &mut Tx) -> bool {
    let now = rune::time::Instant::now();
    // Borrowed through `&App`: reaching the cell through `&mut` would mark the plugin host changed
    // on every poll, and stamps and views that read it would rerun every frame.
    let mut calls = app.plugins.mcp_calls.borrow_mut();
    let ids: Vec<u64> = calls.iter().filter(|(_, (_, at))| *at <= now).map(|(id, _)| *id).collect();
    let late: Vec<McpCall> = ids.into_iter().filter_map(|id| calls.remove(&id)).map(|(call, _)| call).collect();
    let next = calls.values().map(|(_, at)| *at).min();
    MCP_WAKE.with(|cell| match (cell.get(), next) {
        (_, None) => cell.set(McpWake::Idle),
        (McpWake::Armed(prev), Some(at)) if prev > now && prev <= at => {}
        (_, Some(at)) => {
            cell.set(McpWake::Armed(at));
            tx.wake_after(at.saturating_duration_since(now));
        }
    });
    let any = !late.is_empty();
    for call in late {
        call.respond(McpResult::error("The tool didn't answer in time"));
    }
    any
}

/// Effective keybind for plugin command `c`: Settings › Shortcuts override if set, else its default.
fn effective_keybind(c: &Cmd) -> Option<&Keybind> {
    crate::keymap::overrides::command(c.id).or(c.keybind.as_ref())
}

/// A Luau command's keybind.
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt);
    if !plain {
        crate::plugin_host::runtime::boot::adopt_later_kinds(app, &["Command"]);
    }
    let hits: Vec<&'static str> = all(app)
        .into_iter()
        .filter(|c| offered(app, c) && effective_keybind(c).is_some_and(|k| k.matches_tx(ev, tx)) && (!plain || c.editable || tx.focused().is_none()))
        .map(|c| c.id)
        .collect();
    hits.into_iter().any(|id| run(app, id, None, tx))
}

/// Whether `ev` is the chord (with Ctrl, Alt or the primary key) of a command a plugin offers
/// here: a focused terminal lets it go to the app (New terminal, Toggle terminal), as Desktop's
/// keymap takes a modified chord on the document's capture phase before the terminal sees it
/// (`command.tsx` `handleKeyDown`).
pub fn takes_chord(app: &App, ev: &KeyEvent, tx: &Tx) -> bool {
    if !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt) {
        return false;
    }
    all(app).iter().any(|c| {
        // Dormant browser pane-scoped commands (`enabled = function() return Browser:Focused() ~= nil end`)
        // cannot fire while the browser plugin is asleep; `browser.open` has no `enabled` fn and still wakes it.
        if c.id.starts_with("browser.") && dormant::recorded_fn(app, "browser", "commands", c.id, "enabled") {
            return false;
        }
        offered(app, c) && effective_keybind(c).is_some_and(|k| k.matches_tx(ev, tx))
    })
}

/// A chord (with Ctrl, Alt or the primary key) of a command of a plugin with panels, ahead of the
/// pane that has the keyboard, as the side region's own commands are: Toggle terminal and New
/// terminal answer inside a focused terminal, Open review inside a focused file.
pub fn panel_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt) {
        return false;
    }
    let panels: Vec<&str> = panels::providers(app).iter().map(|p| p.plugin).collect();
    let hits: Vec<&'static str> = all(app)
        .into_iter()
        .filter(|c| {
            offered(app, c)
                && panels.iter().any(|p| c.id.strip_prefix(*p).is_some_and(|r| r.starts_with('.')))
                && effective_keybind(c).is_some_and(|k| k.matches_tx(ev, tx))
        })
        .map(|c| c.id)
        .collect();
    hits.into_iter().any(|id| run(app, id, None, tx))
}

// ---- Menu items, links, code blocks, MCP and the app menu ------------------------------------------

pub type MenuItem = (&'static str, String, Option<String>, Option<String>, i64);

/// Luau menu items of host menu `menu` (`session.panel`, `server.add`, `server.row`), as
/// `(key, title, description, icon, order)`.
pub fn menu_items(app: &App, menu: &str) -> Vec<MenuItem> {
    app.plugins
        .listed()
        .flat_map(|(_, p)| p.half.contribs.borrow().menu_items.iter().filter(|c| c.spec.menu.as_str() == menu).map(|c| (c.key, c.spec.title.clone(), c.spec.description.clone(), c.spec.icon.clone(), c.spec.order.unwrap_or(0))).collect::<Vec<_>>())
        .collect()
}

/// Plugin `i`'s `session.panel` items for session `session`: those whose `when` takes it, each
/// `opened` and with its `detail` as that session answers them.
pub fn panel_menu_items(app: &App, i: usize, session: &str) -> Vec<crate::panels::PanelLauncherDesc> {
    let p = &app.plugins.list[i];
    // A dormant plugin's item that answers `when` waits for it to start; the rest show from its record.
    let asleep = |key: &str| dormant::recorded_fn(app, &p.manifest.id, "menu_items", key, "when");
    let items: Vec<_> = p.half.contribs.borrow().menu_items.iter().filter(|c| c.spec.menu == opencode_plugin_spec::MenuName::SessionPanel && !asleep(c.key)).map(|c| (c.key, c.spec.clone(), c.f("when").cloned(), c.f("opened").cloned(), c.f("detail").cloned())).collect();
    items
        .into_iter()
        .filter(|(key, _, when, _, _)| when.as_ref().is_none_or(|f| panels::answer(app, i, &format!("when:{key}:{session}"), f, session.to_owned()) == Some(Data::Bool(true))))
        .map(|(key, s, _, opened, detail)| {
            let ask = |what: &str, f: &Function| panels::answer(app, i, &format!("{what}:{key}:{session}"), f, session.to_owned());
            let opened = opened.as_ref().and_then(|f| ask("opened", f));
            let detail = match detail.as_ref().and_then(|f| ask("detail", f)) {
                Some(Data::String(d)) => Some(d),
                _ => s.description.clone(),
            };
            let icon = crate::plugin_host::icons::resolve(&p.manifest.id, s.icon.as_deref().unwrap_or("plus"));
            crate::panels::PanelLauncherDesc::new(intern(&s.id), s.title, icon, s.order.unwrap_or(0) as i32)
                .description(detail)
                .command(s.keybind.as_deref().map(intern))
                .opened(opened == Some(Data::Bool(true)))
        })
        .collect()
}

/// One evaluated `session.message` plugin menu item for a timeline message.
pub struct MessageMenuItem {
    pub key: &'static str,
    pub title: String,
    pub icon: Option<&'static rune::Icon>,
    pub enabled: bool,
}

fn message_ctx_data(session: &str, message_id: &str, role: &str, text: &str) -> Data {
    map([
        ("sessionId", Data::String(session.to_owned())),
        ("messageId", Data::String(message_id.to_owned())),
        ("role", Data::String(role.to_owned())),
        ("text", Data::String(text.to_owned())),
    ])
}

/// Luau `session.message` menu items offered for `(session, message_id, role, text)`.
pub fn message_menu_items(app: &App, session: &str, message_id: &str, role: &str, text: &str) -> Vec<MessageMenuItem> {
    let ctx = message_ctx_data(session, message_id, role, text);
    let mut out = Vec::new();
    for (i, p) in app.plugins.listed() {
        let entries: Vec<_> = p
            .half
            .contribs
            .borrow()
            .menu_items
            .iter()
            .filter(|c| c.spec.menu == opencode_plugin_spec::MenuName::SessionMessage)
            .map(|c| (c.key, c.spec.clone(), c.f("when").cloned(), c.f("enabled").cloned()))
            .collect();
        if entries.is_empty() {
            continue;
        }
        if !p.running() {
            dormant::want_now(app, &p.manifest.id);
            continue;
        }
        let Some(script) = app.plugins.list[i].adopted_script() else { continue };
        let plugin_id = app.plugins.list[i].manifest.id.as_str();
        for (key, spec, when, enabled_fn) in entries {
            if let Some(f) = when {
                let ok = cx::enter(app, || script.eval_fn::<bool>(&f, (message_id.to_owned(), ctx.clone())).unwrap_or(false));
                if !ok {
                    continue;
                }
            }
            let enabled = enabled_fn.map_or(true, |f| {
                cx::enter(app, || script.eval_fn::<bool>(&f, (message_id.to_owned(), ctx.clone())).unwrap_or(true))
            });
            let icon = spec.icon.as_deref().map(|name| crate::plugin_host::icons::resolve(plugin_id, name));
            out.push((spec.order.unwrap_or(0), MessageMenuItem { key, title: spec.title, icon, enabled }));
        }
    }
    out.sort_by_key(|(order, _)| *order);
    out.into_iter().map(|(_, item)| item).collect()
}

/// Runs Luau `session.message` menu item `key` for `(session, message_id, role, text)`.
pub fn run_message_menu_item(app: &mut App, key: &str, session: &str, message_id: &str, role: &str, text: &str, tx: &mut Tx) -> bool {
    dormant::wake_owners(app, |c| c.menu_items.iter().any(|c| c.key == key));
    let found = app.plugins.running().find_map(|(i, p)| {
        Some((i, p.half.contribs.borrow().menu_items.iter().find(|c| c.key == key)?.f("run")?.clone()))
    });
    let Some((i, f)) = found else { return false };
    let ctx = message_ctx_data(session, message_id, role, text);
    spawn(app, i, &f, (message_id.to_owned(), ctx), tx);
    true
}

/// Runs Luau menu item `key` for `target`; false when it isn't one.
pub fn run_menu_item(app: &mut App, key: &str, target: &str, tx: &mut Tx) -> bool {
    dormant::wake_owners(app, |c| c.menu_items.iter().any(|c| c.key == key));
    let found = app.plugins.running().find_map(|(i, p)| Some((i, p.half.contribs.borrow().menu_items.iter().find(|c| c.key == key)?.f("run")?.clone())));
    let Some((i, f)) = found else { return false };
    spawn(app, i, &f, (!target.is_empty()).then(|| target.to_owned()), tx);
    true
}

/// Runs menu item `key`'s `hover`, when it has one, for `target`.
pub fn hover_menu_item(app: &mut App, key: &str, target: &str, tx: &mut Tx) {
    dormant::wake_owners(app, |c| c.menu_items.iter().any(|c| c.key == key));
    let found = app.plugins.running().find_map(|(i, p)| Some((i, p.half.contribs.borrow().menu_items.iter().find(|c| c.key == key)?.f("hover")?.clone())));
    if let Some((i, f)) = found {
        spawn(app, i, &f, target.to_owned(), tx);
    }
}

/// Opens `href` with the first Luau link handler whose `match` takes it, highest priority first.
pub fn open_link(app: &mut App, href: &str, tx: &mut Tx) -> bool {
    // Every handler's `match` is asked: the dormant ones start first, and the ones a launch
    // without their record still has queued behind its first frame.
    crate::plugin_host::runtime::boot::adopt_later_kinds(app, &["LinkHandler"]);
    dormant::wake_owners(app, |c| !c.link_handlers.is_empty());
    let mut handlers: Vec<(usize, i64, Function, Function)> = app
        .plugins
        .running()
        .flat_map(|(i, p)| p.half.contribs.borrow().link_handlers.iter().filter_map(|c| Some((i, c.spec.priority.unwrap_or(0), c.f("match")?.clone(), c.f("open")?.clone()))).collect::<Vec<_>>())
        .collect();
    handlers.sort_by_key(|h| -h.1);
    let link = map([("href", Data::String(href.to_owned()))]);
    for (i, _, matches, open) in handlers {
        let Some(script) = app.plugins.list[i].adopted_script() else { continue };
        if cx::enter(app, || script.eval_fn::<bool>(&matches, link.clone())).unwrap_or(false) {
            spawn(app, i, &open, link, tx);
            return true;
        }
    }
    false
}

pub fn run_code_block_action(app: &mut App, key: &str, code: &str, language: &str, tx: &mut Tx) {
    dormant::wake_owners(app, |c| c.code_block_actions.iter().any(|c| c.key == key));
    let found = app.plugins.running().find_map(|(i, p)| Some((i, p.half.contribs.borrow().code_block_actions.iter().find(|c| c.key == key)?.f("run")?.clone())));
    if let Some((i, f)) = found {
        spawn(app, i, &f, map([("code", Data::String(code.to_owned())), ("language", Data::String(language.to_owned()))]), tx);
    }
}

/// Luau MCP tools, window and app halves', as `(name, description, input schema)`.
pub fn mcp_tools(app: &App) -> Vec<(String, String, serde_json::Value)> {
    let window = app.plugins.listed().flat_map(|(_, p)| tools(&p.half.contribs.borrow()));
    let app_tools = app_half::each(|a| Some(tools(&a.half.contribs.borrow()))).into_iter().flatten();
    let dormant = dormant::each_app_half(|_, c| Some(tools(c))).into_iter().flatten();
    window.chain(app_tools).chain(dormant).collect()
}

fn tools(contribs: &plugin::Contribs) -> Vec<(String, String, serde_json::Value)> {
    contribs.mcp_tools.iter().map(|c| (c.spec.name.clone(), c.spec.description.clone(), serde_json::Value::Object(c.spec.input_schema.clone().into_iter().collect()))).collect()
}

/// Runs Luau MCP tool `call.name` for the call of session `session` (in `directory`) as a task,
/// which answers the call when it returns (at once, or after the `...Async` calls it waits on),
/// then carries out what it asked for. Hands the call back when no plugin has the tool.
pub fn mcp_call(app: &mut App, call: McpCall, session: &str, directory: &str, tx: &mut Tx) -> Option<McpCall> {
    dormant::wake_owners(app, |c| c.mcp_tools.iter().any(|t| t.spec.name == call.name));
    let found = app.plugins.running().find_map(|(i, p)| Some((i, p.half.contribs.borrow().mcp_tools.iter().find(|c| c.spec.name == call.name)?.f("call")?.clone())));
    let Some((i, f)) = found else { return Some(call) };
    let Some(script) = app.plugins.list[i].adopted_script() else { return Some(call) };
    let wrap = match script.with_lua(|lua| wrapper(lua, "opencode.tool", TOOL)) {
        Some(Ok(w)) => w,
        _ => {
            call.respond(McpResult::error("The plugin isn't running"));
            return None;
        }
    };
    let input = services::json_to_data(&call.arguments);
    let caller = call.session_id.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| session.to_owned());
    let context = map([("sessionId", Data::String(session.to_owned())), ("directory", Data::String(directory.to_owned()))]);
    let id = app.plugins.next_mcp_call.get() + 1;
    app.plugins.next_mcp_call.set(id);
    app.plugins.mcp_calls.borrow_mut().insert(id, (call, rune::time::Instant::now() + TOOL_TIMEOUT));
    if let Err(e) = cx::enter(app, || script.spawn_fn(&wrap, (f, id, input, context, caller), Some(&mut *tx)))
        && let Some((call, _)) = app.plugins.mcp_calls.borrow_mut().remove(&id)
    {
        call.respond(McpResult::error(e.message));
    }
    super::requests::carry_out(app, tx);
    expire_calls(app, tx);
    None
}

thread_local! {
    /// Last evaluated dynamic `enabled` state per plugin menubar key (from `menubar_sig(app)`
    /// or `menubar_items_in(Some(app))`), so refreshes without an `&App` preserve dynamic state.
    static MENUBAR_ENABLED_CACHE: std::cell::RefCell<std::collections::HashMap<&'static str, bool>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Replaces the cached dynamic menubar `enabled` map after a full `menubar_sig(app)` sweep.
pub(crate) fn replace_menubar_enabled_cache(entries: std::collections::HashMap<&'static str, bool>) {
    MENUBAR_ENABLED_CACHE.with_borrow_mut(|m| *m = entries);
}

/// One plugin-contributed app menu bar item with evaluated dynamic `enabled` state.
#[derive(Clone, Debug)]
pub struct MenubarRow {
    pub key: &'static str,
    pub menu: String,
    pub label: String,
    pub order: i64,
    pub enabled: bool,
    pub after: Option<String>,
    pub bind: Option<String>,
}

/// Evaluates a running app-half menubar item's `enabled` boolean or `() -> boolean` predicate,
/// entering `cx::enter(app, ...)` when `app` is available so predicates can read host services,
/// and falling back to the last cached value when `app` is `None`.
pub(crate) fn eval_menubar_enabled(
    app: Option<&App>,
    script: &rune_luau::Script,
    key: &'static str,
    static_enabled: Option<bool>,
    enabled_fn: Option<&Function>,
    updater_on: bool,
) -> bool {
    if key == "updater.check" {
        return updater_on;
    }
    if let Some(f) = enabled_fn {
        if let Some(a) = app {
            let val = cx::enter(a, || script.eval_fn::<bool>(f, ()).unwrap_or(true));
            MENUBAR_ENABLED_CACHE.with_borrow_mut(|m| {
                m.insert(key, val);
            });
            return val;
        }
        if let Some(cached) = MENUBAR_ENABLED_CACHE.with_borrow(|m| m.get(key).copied()) {
            return cached;
        }
        return script.eval_fn::<bool>(f, ()).unwrap_or(true);
    }
    static_enabled.unwrap_or(true)
}

/// App menu items Luau app halves add, evaluating dynamic `enabled` predicates on live halves
/// inside `cx::enter(app, ...)` when `app` is available.
pub fn menubar_items_in(app: Option<&App>) -> Vec<MenubarRow> {
    let updater_on = crate::updater::shared_enabled();
    let running = app_half::each(|a| {
        let snapshot: Vec<_> = a
            .half
            .contribs
            .borrow()
            .menubar_items
            .iter()
            .map(|c| (c.key, c.spec.clone(), c.f("enabled").cloned()))
            .collect();
        let rows = snapshot
            .into_iter()
            .map(|(key, spec, enabled_fn)| {
                let enabled = eval_menubar_enabled(app, &a.script, key, spec.enabled, enabled_fn.as_ref(), updater_on);
                MenubarRow {
                    key,
                    menu: spec.menu.as_str().to_owned(),
                    label: spec.label,
                    order: spec.order.unwrap_or(0),
                    enabled,
                    after: spec.after,
                    bind: spec.bind,
                }
            })
            .collect::<Vec<_>>();
        Some(rows)
    })
    .into_iter()
    .flatten();
    let dormant = dormant::each_app_half(|_, c| {
        let rows = c
            .menubar_items
            .iter()
            .map(|c| MenubarRow {
                key: c.key,
                menu: c.spec.menu.as_str().to_owned(),
                label: c.spec.label.clone(),
                order: c.spec.order.unwrap_or(0),
                enabled: if c.key == "updater.check" { updater_on } else { c.spec.enabled.unwrap_or(true) },
                after: c.spec.after.clone(),
                bind: c.spec.bind.clone(),
            })
            .collect::<Vec<_>>();
        Some(rows)
    })
    .into_iter()
    .flatten();
    running.chain(dormant).collect()
}

pub fn run_menubar(app: &mut App, key: &str, tx: &mut Tx) -> bool {
    if key == "updater.check" && services::app::channel() != opencode_plugin_spec::Channel::Beta {
        crate::updater::check_with_dialog(app);
        return true;
    }
    dormant::wake_owners(app, |c| c.menubar_items.iter().any(|c| c.key == key));
    let updater_on = crate::updater::shared_enabled();
    let found = app_half::each(|a| {
        let picked = {
            let contribs = a.half.contribs.borrow();
            let item = contribs.menubar_items.iter().find(|c| c.key == key)?;
            (item.key, item.spec.enabled, item.f("enabled").cloned(), item.f("run")?.clone())
        };
        let (item_key, static_enabled, enabled_fn, run_fn) = picked;
        if !eval_menubar_enabled(Some(app), &a.script, item_key, static_enabled, enabled_fn.as_ref(), updater_on) {
            return None;
        }
        Some((a.half.id.clone(), run_fn))
    })
    .into_iter()
    .next();
    let Some((plugin_id, f)) = found else { return false };
    if let Some(target) = app_half::find(&plugin_id) {
        cx::enter(app, || target.script.spawn_fn(&f, (), Some(&mut *tx)).ok());
    }
    super::requests::carry_out(app, tx);
    true
}

/// Runs plugin command `id` (`<plugin>.<command>`); false when it declined or is gone.
pub fn run_command(app: &mut App, id: &str, tx: &mut Tx) -> bool {
    run(app, id, None, tx)
}

/// Runs plugin command `id` from the composer's `/name words` with `words` as its input.
pub fn run_slash(app: &mut App, id: &str, input: &str, tx: &mut Tx) -> bool {
    run(app, id, Some(input), tx)
}

/// One plugin command the composer's `/` offers: hidden ones too (`/btw`), while enabled.
pub struct SlashCommand {
    pub id: &'static str,
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// `/name ` waits for its words rather than running when picked.
    pub args: bool,
}

pub fn slash_commands(app: &App) -> Vec<SlashCommand> {
    all(app).into_iter().filter(|c| offered(app, c)).filter_map(|c| Some(SlashCommand { id: c.id, name: c.slash?, title: c.title, description: c.description, args: c.slash_args })).collect()
}

/// The plugins' commands with their optional palette order: the ones offered now (`only_offered`),
/// or every one, as Settings › Shortcuts lists them. Hidden ones come too, marked: the palette
/// leaves them out.
pub fn commands(app: &App, only_offered: bool) -> Vec<(Option<i64>, crate::commands::Command)> {
    all(app)
        .into_iter()
        .filter(|c| !only_offered || offered(app, c))
        .map(|c| {
            (
                c.order,
                crate::commands::Command {
                    id: c.id,
                    title: c.title,
                    description: c.description,
                    slash: c.slash,
                    keys: None,
                    chord: c.keybind.as_ref().and_then(|k| k.chords().first().copied()),
                    section: c.section,
                    hidden: c.hidden,
                    follows: c.follows,
                    featured: c.featured,
                    run: crate::commands::Run::Plugin(c.id),
                },
            )
        })
        .collect()
}
