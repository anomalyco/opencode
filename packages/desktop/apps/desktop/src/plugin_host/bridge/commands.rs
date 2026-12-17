//! PsychoScript (JS) plugins' commands (palette, keybinds, `/slash`, Settings › Shortcuts by their
//! `section`), menu items, link handlers, code block actions, MCP tools and app menu items, and
//! running their functions in a task with the app in reach.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::client_mcp::{McpCall, McpResult};
use opencode_plugin_runtime::js::{
    Data, HostCtx, JsError, JsFn, JsResult, Val, arg_opt_str, arg_u64, arg_val, json_to_data, map,
};
use rune::{KeyEvent, Keybind, Tx};
use crate::plugin_host::{LiveVm, runtime::engine};

use super::cx;
use crate::App;
use crate::keymap::Section;
use crate::plugin_host::icons::intern;
use crate::plugin_host::services;
use crate::plugin_host::{Life, Tier, app_half, dormant, panels, plugin};

/// Runs `f(...args)` of plugin `i` as a task, then carries out what it asked for.
pub fn spawn(app: &mut App, i: usize, f: &JsFn, args: &[Data], tx: &mut Tx) {
    let Some(p) = app.plugins.list.get(i) else { return };
    dormant::note_in_use(app, &p.manifest.id);
    let Some(script) = p.adopted_script() else { return };
    let Some(eng) = engine::ready(app) else { engine::request_load(app, Some(tx)); return };
    cx::enter(app, || (eng.spawn_fn)(script, f, args, Some(&mut *tx)));
    super::requests::carry_out(app, tx);
}

fn data_truthy(d: &Data) -> bool {
    match d {
        Data::Nil | Data::Bool(false) | Data::Integer(0) => false,
        Data::Number(n) => *n != 0.0 && !n.is_nan(),
        Data::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn eval_bool(script: &dyn LiveVm, f: &JsFn, args: &[Data], default: bool) -> bool {
    engine::ready_any().and_then(|e| (e.eval_fn)(script, f, args)).map_or(default, |d| data_truthy(&d))
}

fn wake_and_find_fn(
    app: &mut App,
    owns: impl Fn(&plugin::Contribs) -> bool,
    pick: impl Fn(&plugin::Contribs) -> Option<JsFn>,
) -> Option<(usize, JsFn)> {
    dormant::wake_owners(app, owns);
    app.plugins.running().find_map(|(i, p)| Some((i, pick(&p.half.contribs.borrow())?)))
}

/// One plugin command as the app lists it.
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

/// Every plugin command, offered here or not.
pub fn all(app: &App) -> Vec<Cmd> {
    let listed: Vec<_> = app
        .plugins
        .listed()
        .flat_map(|(i, p)| p.half.contribs.borrow().commands.iter().map(|c| (i, c.key, c.spec.clone(), c.f("enabled").cloned(), c.f("hidden").cloned())).collect::<Vec<_>>())
        .collect();
    #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
    let mut out: Vec<Cmd> = listed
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
        .collect();
    #[cfg(target_arch = "wasm32")] crate::plugin_host::runtime::psbc_web::extend_loading_commands(app, &mut out);
    out
}

/// Command `key`'s flag `name` (`enabled`, `hidden`): its function's answer ([`cx::answer`]),
/// else a native predicate for a dormant bundled plugin, else its value, else `default`.
fn flag(app: &App, i: usize, key: &str, name: &str, f: Option<&JsFn>, value: Option<bool>, default: bool) -> bool {
    let p = &app.plugins.list[i];
    if let (Some(f), Some(script)) = (f, p.adopted_script()) {
        if script.is_entered() {
            return value.unwrap_or(default);
        }
        let answer = cx::answer(app, p.half.surface_version(Some(script)), format!("command:{key}:{name}"), || {
            engine::ready(app).and_then(|e| (e.eval_fn)(script, f, &[])).map_or(Data::Nil, |d| Data::Bool(data_truthy(&d)))
        });
        return match answer {
            Data::Bool(b) => b,
            _ => default,
        };
    }
    if p.tier == Tier::Bundled
        && matches!(p.life, Life::Dormant)
        && dormant::recorded_fn(app, &p.manifest.id, "commands", key, name)
        && let Some(answer) = super::command_flags::evaluate(app, &p.manifest.id, key, name)
    {
        return answer;
    }
    value.unwrap_or(default)
}

pub use super::command_flags::section;

/// Whether a command is offered now.
pub fn offered(app: &App, c: &Cmd) -> bool {
    c.enabled && (!c.needs_session || app.active_session_id().is_some())
}

/// Runs plugin command `id` with `input`; false when there is none, it is off, or it declined
/// (synchronously returned `false`).
pub fn run(app: &mut App, id: &str, input: Option<&str>, tx: &mut Tx) -> bool {
    // The palette's and Settings' Check for Updates run the host's own check with its progress
    // toast, as the app menu's does, without waking `updater`'s VM.
    if id == "updater.check" && services::app::channel() != opencode_plugin_spec::Channel::Beta && crate::updater::shared_enabled() {
        crate::updater::check_with_dialog(app);
        // Its toast shows in this frame, not at the worker's next wake.
        tx.animated();
        return true;
    }
    #[cfg(target_arch = "wasm32")] let wake_owner = crate::plugin_host::runtime::psbc_web::command_owner_before_wake(app, id);
    crate::plugin_host::runtime::boot::adopt_later_for_command(app, id);
    dormant::wake_owners(app, |c| c.commands.iter().any(|c| c.key == id));
    #[cfg(target_arch = "wasm32")] if crate::plugin_host::runtime::psbc_web::queue_command_if_loading(app, wake_owner, id, input) { return true; }
    if !all(app).iter().any(|c| c.id == id && offered(app, c)) {
        return false;
    }
    let Some((i, f)) = app.plugins.running().find_map(|(i, p)| Some((i, p.half.contribs.borrow().commands.iter().find(|c| c.key == id)?.f("run")?.clone()))) else {
        return false;
    };
    dormant::note_in_use(app, &app.plugins.list[i].manifest.id);
    engine::ready(app).is_some_and(|e| (e.run_command_fn)(app, i, &f, input, tx))
}

pub(in crate::plugin_host) fn run_fn_impl(app: &mut App, i: usize, f: &JsFn, input: Option<&str>, tx: &mut Tx) -> bool {
    let Some(script) = app.plugins.list[i].adopted_script().and_then(engine::as_script) else { return false };
    let Some(Ok(wrap)) = script.with_ctx(command_wrapper) else { return false };
    struct RestoreDeclined(bool);
    impl Drop for RestoreDeclined { fn drop(&mut self) { DECLINED.set(self.0); } }
    let restore = RestoreDeclined(DECLINED.replace(false));
    cx::enter(app, || script.spawn_fn_with(&wrap, |ctx| vec![f.val(ctx), input.map_or(Val::UNDEFINED, |s| ctx.new_str(s))], Some(&mut *tx)).ok());
    let declined = DECLINED.get();
    drop(restore);
    super::requests::carry_out(app, tx);
    !declined
}

thread_local! {
    /// The command that just ran synchronously returned `false`.
    static DECLINED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone)]
struct CommandWrapper(JsFn);

#[derive(Clone)]
struct ToolWrapper(JsFn);

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct ToolScopeEntry {
    target: Option<String>,
    caller: Option<String>,
    deadline: rune::time::Instant,
}

#[derive(Default)]
struct ToolScopeState {
    active: Vec<u64>,
    in_flight: HashMap<u64, ToolScopeEntry>,
}

#[derive(Clone, Default)]
struct ToolScopes(Rc<RefCell<ToolScopeState>>);

/// Runs a command and notes whether it synchronously returned `false`.
const COMMAND_JS: &str = r#"return (function(declined) {
  return function(f, input) {
    const answer = f(input);
    if (answer === false) declined();
    return answer;
  };
});"#;

/// Runs an MCP tool's `call` (sync or async Promise-returning) and answers the call with what it
/// returns, resolves to, or throws/rejects with, tracking the active and in-flight session scopes.
const TOOL_JS: &str = r#"return (function(enter, leaveSync, finish) {
  return function(f, id, args, context, targetId, callerId) {
    const target = (typeof targetId === "string") ? targetId : null;
    const caller = (typeof callerId === "string") ? callerId : target;
    enter(id, target, caller);
    let res;
    try { res = f(args, context); } catch (err) { leaveSync(id); finish(id, false, err); return; }
    leaveSync(id);
    if (res && typeof res === "object" && typeof res.then === "function") {
      res.then(function(val) { finish(id, true, val); }, function(err) { finish(id, false, err); });
    } else {
      finish(id, true, res);
    }
  };
});"#;

/// Paired routed `target` and original `caller` session IDs for one live in-flight MCP tool call.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Debug)]
pub struct ToolScope {
    pub target: Option<String>,
    pub caller: Option<String>,
}

/// Active `(target, caller)` scopes and all live in-flight MCP tool scopes from one VM snapshot.
#[derive(Clone, Debug, Default)]
pub struct ToolScopeSnapshot {
    pub target: Option<Option<String>>,
    pub caller: Option<Option<String>>,
    pub in_flight: Vec<ToolScope>,
}

/// Result of resolving a requested session ID against live in-flight MCP tool callers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallerTarget<'a> {
    NoMatch,
    Unique(&'a str),
    Conflict,
}

/// Maps `caller` to its routed target when every live in-flight entry matching `caller` agrees on
/// one non-null target; returns `Conflict` if a matching entry lacks a target or disagrees.
pub fn in_flight_caller_target<'a>(in_flight: &'a [ToolScope], caller: &str) -> CallerTarget<'a> {
    let mut target: Option<&'a str> = None;
    for entry in in_flight {
        if entry.caller.as_deref() != Some(caller) {
            continue;
        }
        let Some(entry_target) = entry.target.as_deref() else { return CallerTarget::Conflict };
        match target {
            None => target = Some(entry_target),
            Some(prev) if prev == entry_target => {}
            Some(_) => return CallerTarget::Conflict,
        }
    }
    target.map_or(CallerTarget::NoMatch, CallerTarget::Unique)
}

/// Active and live in-flight paired `(target, caller)` MCP tool scopes in this VM, pruned against
/// `TOOL_TIMEOUT` deadlines in a single snapshot.
#[cfg(not(target_arch = "wasm32"))]
pub fn current_tool_scope_snapshot(ctx: &HostCtx<'_>) -> ToolScopeSnapshot {
    let Some(scopes) = ctx.get_user_data::<ToolScopes>() else {
        return ToolScopeSnapshot::default();
    };
    let now = rune::time::Instant::now();
    let mut state = scopes.0.borrow_mut();
    state.in_flight.retain(|_, entry| entry.deadline > now);
    let active = state.active.last().and_then(|id| state.in_flight.get(id));
    let target = active.map(|e| e.target.clone());
    let caller = active.map(|e| e.caller.clone());
    let in_flight = state
        .in_flight
        .values()
        .map(|e| ToolScope { target: e.target.clone(), caller: e.caller.clone() })
        .collect();
    ToolScopeSnapshot { target, caller, in_flight }
}

/// Target session scope for the running JS execution: `(Some(sid), _)` inside an MCP tool call,
/// else `(None, in_flight)` with any in-flight MCP tool target session IDs in this VM.
#[cfg(not(target_arch = "wasm32"))]
pub fn current_tool_scope(ctx: &HostCtx<'_>) -> (Option<Option<String>>, Vec<String>) {
    let snap = current_tool_scope_snapshot(ctx);
    (snap.target, snap.in_flight.into_iter().filter_map(|e| e.target).collect())
}

fn pin_wrapper(ctx: &mut HostCtx<'_>, chunk: &'static str, src: &'static str, args: &[Val]) -> JsResult<JsFn> {
    let f_val = opencode_plugin_runtime::chunk::eval_call(ctx, chunk, src, args)?;
    JsFn::pin(ctx, f_val)
        .ok_or_else(|| JsError::runtime(format!("{}: wrapper not callable", chunk.trim_start_matches('='))))
}

fn pop_active(active: &mut Vec<u64>, id: u64) {
    if let Some(pos) = active.iter().rposition(|&x| x == id) {
        active.remove(pos);
    }
}

fn command_wrapper(ctx: &mut HostCtx<'_>) -> JsResult<JsFn> {
    if let Some(w) = ctx.get_user_data::<CommandWrapper>() {
        return Ok(w.0);
    }
    let declined = ctx.new_local_fn("opencode.command.declined", |_, _| {
        DECLINED.set(true);
        Ok(Val::UNDEFINED)
    });
    let f = pin_wrapper(ctx, "=opencode.command", COMMAND_JS, &[declined])?;
    ctx.set_user_data(CommandWrapper(f.clone()));
    Ok(f)
}

fn tool_wrapper(ctx: &mut HostCtx<'_>) -> JsResult<JsFn> {
    if let Some(w) = ctx.get_user_data::<ToolWrapper>() {
        return Ok(w.0);
    }
    let scopes = ctx.with_user_data_or_default::<ToolScopes, _>(|s| s.clone()).unwrap_or_default();
    let enter_scopes = scopes.clone();
    let enter = ctx.new_local_fn("opencode.tool.enter", move |ctx, args| {
        let (id, target, caller) = (
            arg_u64(args, 0).map_err(|e| e.to_val(ctx))?,
            arg_opt_str(ctx, args, 1).map_err(|e| e.to_val(ctx))?,
            arg_opt_str(ctx, args, 2).map_err(|e| e.to_val(ctx))?,
        );
        let mut st = enter_scopes.0.borrow_mut();
        st.in_flight.insert(id, ToolScopeEntry { target, caller, deadline: rune::time::Instant::now() + TOOL_TIMEOUT });
        st.active.push(id);
        Ok(Val::UNDEFINED)
    });
    let leave_scopes = scopes.clone();
    let leave_sync = ctx.new_local_fn("opencode.tool.leaveSync", move |ctx, args| {
        pop_active(&mut leave_scopes.0.borrow_mut().active, arg_u64(args, 0).map_err(|e| e.to_val(ctx))?);
        Ok(Val::UNDEFINED)
    });
    let finish = ctx.new_local_fn("opencode.tool.finish", move |ctx, args| {
        let id = arg_u64(args, 0).map_err(|e| e.to_val(ctx))?;
        let (ok, value) = (args.get(1).as_bool().unwrap_or(false), arg_val(args, 2));
        {
            let mut st = scopes.0.borrow_mut();
            st.in_flight.remove(&id);
            pop_active(&mut st.active, id);
        }
        if let Some((call, _)) = cx::with_app(|app| app.plugins.mcp_calls.borrow_mut().remove(&id)).flatten() {
            call.respond(tool_result(ctx, ok, value));
        }
        Ok(Val::UNDEFINED)
    });
    let f = pin_wrapper(ctx, "=opencode.tool", TOOL_JS, &[enter, leave_sync, finish])?;
    ctx.set_user_data(ToolWrapper(f.clone()));
    Ok(f)
}

/// What a tool's task ended with, as an MCP result: its error, an `McpImage`, its text, or its
/// value as JSON.
fn tool_result(ctx: &mut HostCtx<'_>, ok: bool, value: Val) -> McpResult {
    if !ok {
        let msg = if value.is_nullish() { "The tool failed".to_owned() } else { ctx.format_val(value) };
        return McpResult::error(msg);
    }
    if value.is_str() {
        return McpResult::text(ctx.as_str(value).unwrap_or_default());
    }
    let data = Data::from_val(ctx, value);
    if let (Some(text), Some(image), Some(mime)) = (data.get("text").as_str(), data.get("image").as_str(), data.get("mimeType").as_str()) {
        return McpResult::with_image(text, image, mime);
    }
    McpResult::json(data.to_json())
}

/// How long an MCP tool's task may run before its call fails.
const TOOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Answers the MCP calls whose tools ran past their time, and asks for a wake at the next
/// deadline using per-window `RUNE_MCP_STAMP` state; true when one was answered.
pub fn expire_calls(app: &mut App, tx: &mut Tx) -> bool {
    if rune::Tracked::untracked(&app.plugins).mcp_calls.borrow().is_empty() {
        crate::rune_mcp::reset_mcp_wake(app);
        return false;
    }
    let now = rune::time::Instant::now();
    // Borrowed through `&App`: reaching the cell through `&mut` would mark the plugin host changed
    // on every poll, and stamps and views that read it would rerun every frame.
    let mut calls = app.plugins.mcp_calls.borrow_mut();
    let ids: Vec<u64> = calls.iter().filter(|(_, (_, at))| *at <= now).map(|(id, _)| *id).collect();
    let late: Vec<McpCall> = ids.into_iter().filter_map(|id| calls.remove(&id)).map(|(call, _)| call).collect();
    let next = calls.values().map(|(_, at)| *at).min();
    drop(calls);
    crate::rune_mcp::sync_mcp_wake(app, now, next, tx);
    let any = !late.is_empty();
    for call in late {
        call.respond(McpResult::error("The tool didn't answer in time"));
    }
    any
}

/// Whether plugin command `c`'s effective keybind (Settings › Shortcuts override, else default) matches `ev`.
fn effective_keybind_matches(c: &Cmd, ev: &KeyEvent, tx: &Tx) -> bool {
    crate::keymap::overrides::command(c.id).as_deref().or(c.keybind.as_ref()).is_some_and(|k| k.matches_tx(ev, tx))
}

fn run_matching_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx, extra: impl Fn(&Cmd) -> bool) -> bool {
    let hits: Vec<&'static str> = all(app)
        .into_iter()
        .filter(|c| offered(app, c) && effective_keybind_matches(c, ev, tx) && extra(c))
        .map(|c| c.id)
        .collect();
    hits.into_iter().any(|id| run(app, id, None, tx))
}

/// A plugin command's keybind.
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if matches!(ev.key, rune::Key::Modifier { .. }) {
        return false;
    }
    crate::plugin_host::runtime::boot::adopt_later_for_key(app, ev, tx);
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt);
    let unfocused = tx.focused().is_none();
    run_matching_key(app, ev, tx, |c| !plain || c.editable || unfocused)
}

/// Whether `ev` is the chord (with Ctrl, Alt or the primary key) of a command a plugin offers
/// here: a focused terminal lets it go to the app (New terminal, Toggle terminal), as Desktop's
/// keymap takes a modified chord on the document's capture phase before the terminal sees it
/// (`command.tsx` `handleKeyDown`).
pub fn takes_chord(app: &App, ev: &KeyEvent, tx: &Tx) -> bool {
    (ev.mods.cmd || ev.mods.ctrl || ev.mods.alt)
        && all(app).iter().any(|c| offered(app, c) && effective_keybind_matches(c, ev, tx))
}

/// A chord (with Ctrl, Alt or the primary key) of a command of a plugin with panels, ahead of the
/// pane that has the keyboard, as the side region's own commands are: Toggle terminal and New
/// terminal answer inside a focused terminal, Open review inside a focused file.
pub fn panel_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt) || matches!(ev.key, rune::Key::Modifier { .. }) {
        return false;
    }
    crate::plugin_host::runtime::boot::adopt_later_for_panel_key(app, ev, tx);
    let panels: Vec<&str> = panels::providers(app).iter().map(|p| p.plugin).collect();
    run_matching_key(app, ev, tx, |c| panels.iter().any(|p| c.id.strip_prefix(*p).is_some_and(|r| r.starts_with('.'))))
}

// ---- Menu items, links, code blocks, MCP and the app menu ------------------------------------------

pub type MenuItem = (&'static str, String, Option<String>, Option<String>, i64);

/// Plugin menu items of host menu `menu` (`session.panel`, `server.add`, `server.row`), as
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
    let p = &rune::Tracked::untracked(&app.plugins).list[i];
    // A dormant plugin's item that answers `when` waits for it to start; the rest show from its record.
    let asleep = |key: &str| dormant::recorded_fn(app, &p.manifest.id, "menu_items", key, "when");
    let items: Vec<_> = p.half.contribs.borrow().menu_items.iter().filter(|c| c.spec.menu == opencode_plugin_spec::MenuName::SessionPanel && !asleep(c.key)).map(|c| (c.key, c.spec.clone(), c.f("when").cloned(), c.f("opened").cloned(), c.f("detail").cloned())).collect();
    let session_arg = [Data::String(session.to_owned())];
    items
        .into_iter()
        .filter(|(key, _, when, _, _)| when.as_ref().is_none_or(|f| panels::answer(app, i, &format!("when:{key}:{session}"), f, &session_arg) == Some(Data::Bool(true))))
        .map(|(key, s, _, opened, detail)| {
            let ask = |what: &str, f: &JsFn| panels::answer(app, i, &format!("{what}:{key}:{session}"), f, &session_arg);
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
    pub icon: Option<rune::IconSource>,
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

/// Plugin `session.message` menu items offered for `(session, message_id, role, text)`.
pub fn message_menu_items(app: &App, session: &str, message_id: &str, role: &str, text: &str) -> Vec<MessageMenuItem> {
    let args = [Data::String(message_id.to_owned()), message_ctx_data(session, message_id, role, text)];
    let mut out = Vec::new();
    for (i, p) in app.plugins.listed() {
        let entries: Vec<_> = p.half.contribs.borrow().menu_items.iter().filter(|c| c.spec.menu == opencode_plugin_spec::MenuName::SessionMessage).map(|c| (c.key, c.spec.clone(), c.f("when").cloned(), c.f("enabled").cloned())).collect();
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
            if let Some(f) = when
                && !cx::enter(app, || eval_bool(script, &f, &args, false))
            {
                continue;
            }
            let enabled = enabled_fn.map_or(true, |f| cx::enter(app, || eval_bool(script, &f, &args, true)));
            let icon = spec.icon.as_deref().map(|name| crate::plugin_host::icons::resolve(plugin_id, name));
            out.push((spec.order.unwrap_or(0), MessageMenuItem { key, title: spec.title, icon, enabled }));
        }
    }
    out.sort_by_key(|(order, _)| *order);
    out.into_iter().map(|(_, item)| item).collect()
}

fn find_menu_fn(app: &mut App, key: &str, name: &str) -> Option<(usize, JsFn)> {
    crate::plugin_host::runtime::boot::adopt_later_for_menu(app, key);
    wake_and_find_fn(app, |c| c.menu_items.iter().any(|c| c.key == key), |c| c.menu_items.iter().find(|c| c.key == key)?.f(name).cloned())
}

/// Runs plugin `session.message` menu item `key` for `(session, message_id, role, text)`.
pub fn run_message_menu_item(app: &mut App, key: &str, session: &str, message_id: &str, role: &str, text: &str, tx: &mut Tx) -> bool {
    let Some((i, f)) = find_menu_fn(app, key, "run") else { return false };
    spawn(app, i, &f, &[Data::String(message_id.to_owned()), message_ctx_data(session, message_id, role, text)], tx);
    true
}

/// Runs plugin menu item `key` for `target`; false when it isn't one.
pub fn run_menu_item(app: &mut App, key: &str, target: &str, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")] let wake_owner = crate::plugin_host::runtime::psbc_web::menu_owner_before_wake(app, key);
    let Some((i, f)) = find_menu_fn(app, key, "run") else {
        #[cfg(target_arch = "wasm32")] return crate::plugin_host::runtime::psbc_web::queue_menu_item_if_loading(app, wake_owner, key, target);
        #[cfg(not(target_arch = "wasm32"))] return false;
    };
    let args = if target.is_empty() { Vec::new() } else { vec![Data::String(target.to_owned())] };
    spawn(app, i, &f, &args, tx);
    true
}

/// Runs menu item `key`'s `hover`, when it has one, for `target`.
pub fn hover_menu_item(app: &mut App, key: &str, target: &str, tx: &mut Tx) {
    if let Some((i, f)) = find_menu_fn(app, key, "hover") {
        spawn(app, i, &f, &[Data::String(target.to_owned())], tx);
    }
}

/// Opens `href` with the first plugin link handler whose `match` takes it, highest priority first.
pub fn open_link(app: &mut App, href: &str, tx: &mut Tx) -> bool {
    // Every handler's `match` is asked: the dormant ones start first, and the ones a launch
    // without their record still has queued behind its first frame.
    crate::plugin_host::runtime::boot::doze_owed(app);
    crate::plugin_host::runtime::boot::adopt_later_kinds(app, &["LinkHandler"]);
    dormant::wake_owners(app, |c| !c.link_handlers.is_empty());
    let mut handlers: Vec<(usize, i64, JsFn, JsFn)> = app
        .plugins
        .running()
        .flat_map(|(i, p)| p.half.contribs.borrow().link_handlers.iter().filter_map(|c| Some((i, c.spec.priority.unwrap_or(0), c.f("match")?.clone(), c.f("open")?.clone()))).collect::<Vec<_>>())
        .collect();
    handlers.sort_by_key(|h| -h.1);
    let args = [map([("href", Data::String(href.to_owned()))])];
    for (i, _, matches, open) in handlers {
        let Some(script) = app.plugins.list[i].adopted_script() else { continue };
        if cx::enter(app, || eval_bool(script, &matches, &args, false)) {
            spawn(app, i, &open, &args, tx);
            return true;
        }
    }
    #[cfg(target_arch = "wasm32")] { crate::plugin_host::runtime::psbc_web::queue_link_if_loading(app, href) }
    #[cfg(not(target_arch = "wasm32"))] { false }
}

pub fn run_code_block_action(app: &mut App, key: &str, code: &str, language: &str, tx: &mut Tx) {
    if let Some((i, f)) = wake_and_find_fn(app, |c| c.code_block_actions.iter().any(|c| c.key == key), |c| c.code_block_actions.iter().find(|c| c.key == key)?.f("run").cloned()) {
        spawn(app, i, &f, &[map([("code", Data::String(code.to_owned())), ("language", Data::String(language.to_owned()))])], tx);
    }
}

/// Plugin MCP tools, window and app halves', as `(name, description, input schema)`.
pub fn mcp_tools(app: &App) -> Vec<(String, String, serde_json::Value)> {
    let window = app.plugins.listed().flat_map(|(_, p)| tools(&p.half.contribs.borrow()));
    let app_tools = app_half::each(|a| Some(tools(&a.half.contribs.borrow()))).into_iter().flatten();
    let dormant = dormant::each_app_half(|_, c| Some(tools(c))).into_iter().flatten();
    window.chain(app_tools).chain(dormant).collect()
}

fn tools(contribs: &plugin::Contribs) -> Vec<(String, String, serde_json::Value)> {
    contribs.mcp_tools.iter().map(|c| (c.spec.name.clone(), c.spec.description.clone(), serde_json::Value::Object(c.spec.input_schema.clone().into_iter().collect()))).collect()
}

/// Runs plugin MCP tool `call.name` routed to session `session` (in `directory`) as a task,
/// which answers the call when it returns or resolves, then carries out what it asked for.
/// Hands the call back when no plugin has the tool.
pub fn mcp_call(app: &mut App, call: McpCall, session: &str, directory: &str, tx: &mut Tx) -> Option<McpCall> {
    #[cfg(target_arch = "wasm32")] let wake_owner = crate::plugin_host::runtime::psbc_web::mcp_owner_before_wake(app, &call.name);
    crate::plugin_host::runtime::boot::adopt_later_for_mcp(app, &call.name);
    let Some((i, f)) = wake_and_find_fn(app, |c| c.mcp_tools.iter().any(|t| t.spec.name == call.name), |c| c.mcp_tools.iter().find(|c| c.spec.name == call.name)?.f("call").cloned()) else {
        #[cfg(target_arch = "wasm32")] return crate::plugin_host::runtime::psbc_web::queue_mcp_if_loading(app, wake_owner.as_deref(), call, session, directory);
        #[cfg(not(target_arch = "wasm32"))] return Some(call);
    };
    dormant::note_in_use(app, &app.plugins.list[i].manifest.id);
    if app.plugins.list[i].adopted_script().is_none() { return Some(call); }
    let Some(eng) = engine::ready(app) else { return Some(call) };
    (eng.run_mcp_call)(app, i, &f, call, session, directory, tx);
    None
}

pub(in crate::plugin_host) fn run_mcp_call_impl(app: &mut App, i: usize, f: &JsFn, call: McpCall, session: &str, directory: &str, tx: &mut Tx) {
    let Some(script) = app.plugins.list[i].adopted_script().and_then(engine::as_script) else {
        call.respond(McpResult::error("The plugin isn't running")); return;
    };
    let Some(Ok(wrap)) = script.with_ctx(tool_wrapper) else {
        let fatal = script.with_session(|session| session.is_fatal()).unwrap_or(false);
        call.respond(McpResult::error(if fatal {
            "The plugin stopped after a fatal error; reload it to use its tools again"
        } else {
            "The plugin isn't running"
        }));
        return;
    };
    let input = json_to_data(&call.arguments);
    let caller = call.session_id.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| session.to_owned());
    let context = map([("sessionId", Data::String(caller.clone())), ("directory", Data::String(directory.to_owned())), ("targetSessionId", Data::String(session.to_owned()))]);
    let id = app.plugins.next_mcp_call.get() + 1;
    app.plugins.next_mcp_call.set(id);
    app.plugins.mcp_calls.borrow_mut().insert(id, (call, rune::time::Instant::now() + TOOL_TIMEOUT));
    let spawn_res = cx::enter(app, || script.spawn_fn_with(&wrap, move |ctx| vec![f.val(ctx), Val::num(id as f64), input.to_val(ctx), context.to_val(ctx), ctx.new_str(session), ctx.new_str(&caller)], Some(&mut *tx)));
    if let Err(e) = spawn_res && let Some((call, _)) = app.plugins.mcp_calls.borrow_mut().remove(&id) { call.respond(McpResult::error(e.message)); }
    super::requests::carry_out(app, tx);
    expire_calls(app, tx);
}

thread_local! {
    /// Last evaluated dynamic `enabled` state per plugin menubar key (from `menubar_sig(app)`
    /// or `menubar_items_in(Some(app))`), so refreshes without an `&App` preserve dynamic state.
    static MENUBAR_ENABLED_CACHE: RefCell<HashMap<&'static str, bool>> = RefCell::new(HashMap::new());
}

/// Replaces the cached dynamic menubar `enabled` map after a full `menubar_sig(app)` sweep.
pub(crate) fn replace_menubar_enabled_cache(entries: HashMap<&'static str, bool>) {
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

fn menubar_row(key: &'static str, s: &opencode_plugin_spec::MenubarItemSpec, enabled: bool) -> MenubarRow {
    // Check for Updates… names the updater's discrete phase: Downloading Update…, Restart to Update.
    // Beta keeps its check-only item (`run_menubar`), so its words stay Check for Updates….
    let phased = key == "updater.check" && services::app::channel() != opencode_plugin_spec::Channel::Beta;
    let label = phased.then(|| crate::updater::menu_label(&crate::updater::menu_item())).flatten().unwrap_or_else(|| s.label.clone());
    MenubarRow { key, menu: s.menu.as_str().to_owned(), label, order: s.order.unwrap_or(0), enabled, after: s.after.clone(), bind: s.bind.clone() }
}

/// Evaluates a running app-half menubar item's `enabled` boolean or `() => boolean` predicate,
/// entering `cx::enter(app, ...)` when `app` is available so predicates can read host services,
/// and falling back to the last cached value when `app` is `None`.
pub(crate) fn eval_menubar_enabled(app: Option<&App>, script: &dyn LiveVm, key: &'static str, static_enabled: Option<bool>, enabled_fn: Option<&JsFn>, updater_on: bool) -> bool {
    if key == "updater.check" {
        return updater_on;
    }
    let Some(f) = enabled_fn else { return static_enabled.unwrap_or(true) };
    if let Some(a) = app {
        let val = cx::enter(a, || eval_bool(script, f, &[], true));
        MENUBAR_ENABLED_CACHE.with_borrow_mut(|m| { m.insert(key, val); });
        return val;
    }
    MENUBAR_ENABLED_CACHE.with_borrow(|m| m.get(key).copied()).unwrap_or_else(|| eval_bool(script, f, &[], true))
}

/// App menu items plugin app halves add, evaluating dynamic `enabled` predicates on live halves
/// inside `cx::enter(app, ...)` when `app` is available.
pub fn menubar_items_in(app: Option<&App>) -> Vec<MenubarRow> {
    let updater_on = crate::updater::shared_enabled();
    let running = app_half::each(|a| {
        let snap: Vec<_> = a.half.contribs.borrow().menubar_items.iter().map(|c| (c.key, c.spec.clone(), c.f("enabled").cloned())).collect();
        Some(snap.into_iter().map(|(k, s, f)| menubar_row(k, &s, eval_menubar_enabled(app, &*a.script, k, s.enabled, f.as_ref(), updater_on))).collect::<Vec<_>>())
    }).into_iter().flatten();
    let dormant = dormant::each_app_half(|_, c| {
        Some(c.menubar_items.iter().map(|c| menubar_row(c.key, &c.spec, if c.key == "updater.check" { updater_on } else { c.spec.enabled.unwrap_or(true) })).collect::<Vec<_>>())
    }).into_iter().flatten();
    running.chain(dormant).collect()
}

pub fn run_menubar(app: &mut App, key: &str, tx: &mut Tx) -> bool {
    if key == "updater.check" && services::app::channel() != opencode_plugin_spec::Channel::Beta {
        crate::updater::run_menu(app);
        // Its toast shows in this frame, not at the worker's next wake.
        tx.animated();
        return true;
    }
    dormant::wake_owners(app, |c| c.menubar_items.iter().any(|c| c.key == key));
    let updater_on = crate::updater::shared_enabled();
    let found = app_half::each(|a| {
        let (item_key, static_enabled, enabled_fn, run_fn) = {
            let contribs = a.half.contribs.borrow();
            let item = contribs.menubar_items.iter().find(|c| c.key == key)?;
            (item.key, item.spec.enabled, item.f("enabled").cloned(), item.f("run")?.clone())
        };
        if !eval_menubar_enabled(Some(app), &*a.script, item_key, static_enabled, enabled_fn.as_ref(), updater_on) {
            return None;
        }
        Some((a.half.id.clone(), run_fn))
    }).into_iter().next();
    let Some((plugin_id, f)) = found else { return false };
    let _ = crate::plugin_host::ensure_plugin_running(app, &plugin_id);
    dormant::note_in_use(app, &plugin_id);
    if let (Some(eng), Some(target)) = (engine::ready(app), app_half::find(&plugin_id)) {
        cx::enter(app, || (eng.spawn_fn)(&*target.script, &f, &[], Some(&mut *tx)));
    }
    super::requests::carry_out(app, tx);
    true
}

/// Runs plugin command `id` (`<plugin>.<command>`); false when it declined or is gone.
pub fn run_command(app: &mut App, id: &str, tx: &mut Tx) -> bool { run(app, id, None, tx) }
pub fn run_slash(app: &mut App, id: &str, input: &str, tx: &mut Tx) -> bool { run(app, id, Some(input), tx) }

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
            (c.order, crate::commands::Command {
                id: c.id,
                title: c.title,
                description: c.description,
                slash: c.slash,
                complete: None,
                keys: None,
                chord: c.keybind.as_ref().and_then(|k| k.chords().first().copied()),
                section: c.section,
                hidden: c.hidden,
                follows: c.follows,
                featured: c.featured,
                run: crate::commands::Run::Plugin(c.id),
            })
        })
        .collect()
}
