//! PsychoScript (JS) plugins' commands (palette, keybinds, `/slash`, Settings › Shortcuts by their
//! `section`), menu items, link handlers, code block actions, MCP tools and app menu items, and
//! running their functions in a task with the app in reach.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::client_mcp::{McpCall, McpResult, McpTool};
use opencode_plugin_runtime::js::{
    Data, HostCtx, JsError, JsFn, JsResult, Val, arg_opt_str, arg_u64, arg_val, json_to_data, map,
};
use rune::{Keybind, Tx};
use rustc_hash::FxHashMap;
use crate::plugin_host::{LiveVm, runtime::engine};

mod key;
pub(crate) use key::{is_slash_only_spec, slash_only_ids};
pub use key::{key, panel_key, takes_chord};

pub(in crate::plugin_host) mod menus;
pub use menus::{
    hover_menu_item, link_handler_exists, menu_items,
    message_menu_items, panel_menu_items, run_menu_item, run_message_menu_item,
    composer_add_menu_items, server_row_menu_items, session_row_menu_items,
};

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
    pub slash_aliases: Vec<&'static str>,
    pub slash_args: bool,
    pub keybind: Option<Keybind>,
    pub order: Option<i64>,
    pub section: Option<Section>,
    pub hidden: bool,
    pub slash_only: bool,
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
    let mut listed = Vec::new();
    for (i, p) in app.plugins.listed() {
        listed.extend(p.half.contribs.borrow().commands.iter().map(|c| (i, c.key, c.spec.clone(), c.f("enabled").cloned(), c.f("hidden").cloned())));
    }
    #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
    let mut out: Vec<Cmd> = listed
        .into_iter()
        .map(|(i, key, s, enabled, hidden)| Cmd {
            id: key,
            title: intern(&s.title),
            description: intern(s.description.as_deref().unwrap_or_default()),
            slash: s.slash.as_ref().map(|sl| intern(sl.name.trim_start_matches('/'))),
            slash_aliases: slash_aliases(s.slash.as_ref()),
            slash_args: s.slash.as_ref().is_some_and(|sl| sl.arguments == Some(true)),
            keybind: s.bind.as_deref().and_then(key::parse_cached_bind),
            order: s.order,
            section: s.section.map(section),
            hidden: flag(app, i, key, "hidden", hidden.as_ref(), s.hidden, false),
            slash_only: is_slash_only_spec(&s, hidden.is_some()),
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

/// Whether plugin command `id` is offered now, matching `all(app)` without building other commands.
fn is_command_offered(app: &App, id: &str) -> bool {
    let (has_session, mut candidates) = (app.active_session_id().is_some(), Vec::new());
    #[cfg(target_arch = "wasm32")] let mut owned_by_listed = false;
    for (i, p) in app.plugins.listed() {
        for c in &p.half.contribs.borrow().commands {
            if c.key != id { continue; }
            #[cfg(target_arch = "wasm32")] { owned_by_listed = true; }
            if c.spec.requires_session == Some(true) && !has_session { continue; }
            match (c.f("enabled"), p.tier == Tier::Bundled && matches!(p.life, Life::Dormant)) {
                (None, false) => if c.spec.enabled != Some(false) { return true; },
                (f, _) => candidates.push((i, c.key, c.spec.enabled, f.cloned())),
            }
        }
    }
    // All `contribs` borrows are dropped before evaluating `enabled` flags.
    for (i, key, enabled, f) in candidates { if flag(app, i, key, "enabled", f.as_ref(), enabled, true) { return true; } }
    #[cfg(target_arch = "wasm32")] if !owned_by_listed && app.plugins.list.iter().any(|p| matches!(p.life, Life::Loading)) {
        let mut loading = Vec::new();
        crate::plugin_host::runtime::psbc_web::extend_loading_commands(app, &mut loading);
        return loading.iter().any(|c| c.id == id && offered(app, c));
    }
    false
}

/// Outcome of dispatching a plugin command or slash command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlashRun {
    /// Executed synchronously without declining or failing.
    Ran,
    /// Queued on `wasm32` while the owning plugin finishes loading.
    Queued,
    /// Matched an offered command, but synchronous execution declined or failed.
    Failed,
    /// No matching, offered, runnable command was found.
    NotHandled,
}

/// Runs plugin command `id` with `input`; false when there is none, it is off, or it declined
/// or failed synchronously.
pub fn run(app: &mut App, id: &str, input: Option<&str>, tx: &mut Tx) -> bool {
    matches!(run_with_on_ran(app, id, input, None, tx, None), SlashRun::Ran | SlashRun::Queued)
}

/// Runs plugin command `id` with `input`, returning the exact [`SlashRun`] outcome and invoking
/// `on_ran` only once synchronous execution succeeds (including after `wasm32` cold-load replay).
/// When `restore_input` is `Some`, `wasm32` cold-load cancellation/failure restores that
/// unexpanded text instead of `input` (avoiding duplicating preserved composer attachments).
pub(in crate::plugin_host) fn run_with_on_ran(
    app: &mut App,
    id: &str,
    input: Option<&str>,
    #[cfg_attr(not(target_arch = "wasm32"), allow(unused_variables))]
    restore_input: Option<&str>,
    tx: &mut Tx,
    #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
    mut on_ran: Option<Box<dyn FnOnce(&mut App) + 'static>>,
) -> SlashRun {
    // The palette's and Settings' Check for Updates run the host's own check with its progress
    // toast, as the app menu's does, without waking `updater`'s VM.
    if id == "updater.check" && services::app::channel() != opencode_plugin_spec::Channel::Beta && crate::updater::shared_enabled() {
        crate::updater::check_with_dialog(app);
        // Its toast shows in this frame, not at the worker's next wake.
        tx.animated();
        if let Some(cb) = on_ran { cb(app); }
        return SlashRun::Ran;
    }
    #[cfg(target_arch = "wasm32")] let wake_owner = crate::plugin_host::runtime::psbc_web::command_owner_before_wake(app, id);
    crate::plugin_host::runtime::boot::adopt_later_for_command(app, id);
    dormant::wake_owners(app, |c| c.commands.iter().any(|c| c.key == id));
    #[cfg(target_arch = "wasm32")] if crate::plugin_host::runtime::psbc_web::queue_command_if_loading(app, wake_owner, id, input, restore_input, &mut on_ran) { return SlashRun::Queued; }
    if !is_command_offered(app, id) { return SlashRun::NotHandled; }
    let Some((i, f)) = app.plugins.running().find_map(|(i, p)| Some((i, p.half.contribs.borrow().commands.iter().find(|c| c.key == id)?.f("run")?.clone()))) else {
        return SlashRun::NotHandled;
    };
    dormant::note_in_use(app, &app.plugins.list[i].manifest.id);
    if engine::ready(app).is_some_and(|e| (e.run_command_fn)(app, i, &f, input, tx)) {
        if let Some(cb) = on_ran { cb(app); }
        SlashRun::Ran
    } else {
        SlashRun::Failed
    }
}

pub(in crate::plugin_host) fn run_fn_impl(app: &mut App, i: usize, f: &JsFn, input: Option<&str>, tx: &mut Tx) -> bool {
    let Some(script) = app.plugins.list[i].adopted_script().and_then(engine::as_script) else { return false };
    let Some(Ok(wrap)) = script.with_ctx(command_wrapper) else { return false };
    struct RestoreDeclined(bool);
    impl Drop for RestoreDeclined { fn drop(&mut self) { DECLINED.set(self.0); } }
    let restore = RestoreDeclined(DECLINED.replace(false));
    let spawned = cx::enter(app, || script.spawn_fn_with(&wrap, |ctx| [f.val(ctx), input.map_or(Val::UNDEFINED, |s| ctx.new_str(s))], Some(&mut *tx))).is_ok();
    let declined = DECLINED.get();
    drop(restore);
    super::requests::carry_out(app, tx);
    spawned && !declined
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
    in_flight: FxHashMap<u64, ToolScopeEntry>,
}

#[derive(Clone, Default)]
struct ToolScopes(Rc<RefCell<ToolScopeState>>);

/// Runs a command and notes whether it synchronously returned `false` or threw.
const COMMAND_JS: &str = r#"return (function(declined) {
  return function(f, input) {
    let answer;
    try { answer = f(input); } catch (err) { declined(); throw err; }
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

// Keybind dispatch moved to `key.rs`.

// ---- Menu items, links, code blocks, MCP and the app menu ------------------------------------------

// Menu helpers moved to `menus.rs`.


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

/// Plugin MCP tools, window and app halves', built directly as [`McpTool`].
pub fn mcp_tools(app: &App, cap: usize) -> Vec<McpTool> {
    let mut out = Vec::with_capacity(cap);
    for (_, p) in app.plugins.listed() { push_tools(&p.half.contribs.borrow(), &mut out); }
    let _ = app_half::each(|a| { push_tools(&a.half.contribs.borrow(), &mut out); None::<()> });
    let _ = dormant::each_app_half(|_, c| { push_tools(c, &mut out); None::<()> });
    out
}

fn push_tools(contribs: &plugin::Contribs, out: &mut Vec<McpTool>) {
    for c in &contribs.mcp_tools {
        let schema = serde_json::Value::Object(c.spec.input_schema.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
        out.push(McpTool::new(c.spec.name.clone(), c.spec.description.clone(), schema));
    }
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
    let spawn_res = cx::enter(app, || script.spawn_fn_with(&wrap, move |ctx| [f.val(ctx), Val::num(id as f64), input.to_val(ctx), context.to_val(ctx), ctx.new_str(session), ctx.new_str(&caller)], Some(&mut *tx)));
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
#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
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

/// Runs plugin command `id` (`<plugin>.<command>`); false when it declined, failed, or is gone.
pub fn run_command(app: &mut App, id: &str, tx: &mut Tx) -> bool { run(app, id, None, tx) }
/// Runs plugin slash command `id` with `input`, returning its exact [`SlashRun`] outcome.
pub fn run_slash(app: &mut App, id: &str, input: &str, tx: &mut Tx) -> SlashRun {
    run_with_on_ran(app, id, Some(input), None, tx, None)
}
/// Runs plugin slash command `id` with `input`, invoking `on_ran` only once execution succeeds
/// (immediately on synchronous success, or after replay if queued while loading on `wasm32`).
/// When `restore_input` is `Some`, queued `wasm32` cancellation/failure restores that original
/// unexpanded text instead of `input`.
pub fn run_slash_then(
    app: &mut App,
    id: &str,
    input: &str,
    restore_input: Option<&str>,
    tx: &mut Tx,
    on_ran: impl FnOnce(&mut App) + 'static,
) -> SlashRun {
    run_with_on_ran(app, id, Some(input), restore_input, tx, Some(Box::new(on_ran)))
}

/// One plugin command the composer's `/` offers: hidden ones too (`/btw`), while enabled.
pub struct SlashCommand {
    pub id: &'static str,
    pub name: &'static str,
    pub aliases: Vec<&'static str>,
    pub title: &'static str,
    pub description: &'static str,
    /// `/name ` waits for its words rather than running when picked.
    pub args: bool,
    /// Default first chord (lowest `(order, index)` listed match, or loading fallback on `wasm32`),
    /// resolved via `PARSED_BINDS` without applying static binds or user overrides.
    pub default_chord: Option<rune::Chord>,
}

struct SlashCandidate {
    plugin_idx: usize,
    instance_id: u64,
    cmd: SlashCommand,
    enabled: Option<bool>,
    enabled_fn: Option<JsFn>,
}

fn slash_aliases(slash: Option<&opencode_plugin_spec::CommandSlash>) -> Vec<&'static str> {
    let Some(aliases) = slash.and_then(|sl| sl.aliases.as_ref()) else { return Vec::new() };
    aliases.iter().map(|alias| alias.trim_start_matches('/')).filter(|alias| !alias.is_empty()).map(intern).collect()
}
pub fn slash_commands(app: &App) -> Vec<SlashCommand> {
    let has_session = app.active_session_id().is_some();
    let mut candidates: Vec<SlashCandidate> = Vec::new();
    for (plugin_idx, p) in app.plugins.listed() {
        let (instance_id, dormant_bundled) = (p.half.instance_id, p.tier == Tier::Bundled && matches!(p.life, Life::Dormant));
        let contribs = p.half.contribs.borrow();
        for c in &contribs.commands {
            let Some(sl) = &c.spec.slash else { continue };
            if c.spec.requires_session == Some(true) && !has_session { continue; }
            let enabled_fn = c.f("enabled");
            if enabled_fn.is_none() && c.spec.enabled == Some(false) && !dormant_bundled { continue; }
            candidates.push(SlashCandidate {
                plugin_idx, instance_id, enabled: c.spec.enabled, enabled_fn: enabled_fn.cloned(),
                cmd: SlashCommand {
                    id: c.key, name: intern(sl.name.trim_start_matches('/')),
                    aliases: slash_aliases(Some(sl)), title: intern(&c.spec.title),
                    description: intern(c.spec.description.as_deref().unwrap_or_default()),
                    args: sl.arguments == Some(true), default_chord: None,
                },
            });
        }
    }
    // All `contribs` borrows are dropped before evaluating `enabled` flags.
    let mut out: Vec<SlashCommand> = Vec::with_capacity(candidates.len());
    for c in candidates {
        if app.plugins.list.get(c.plugin_idx).is_none_or(|p| p.half.instance_id != c.instance_id) { continue; }
        if flag(app, c.plugin_idx, c.cmd.id, "enabled", c.enabled_fn.as_ref(), c.enabled, true) { out.push(c.cmd); }
    }
    if !out.is_empty() { key::resolve_listed_chords(app, &mut out); }
    #[cfg(target_arch = "wasm32")]
    if app.plugins.list.iter().any(|p| matches!(p.life, Life::Loading)) {
        let mut loading: Vec<Cmd> = Vec::new();
        crate::plugin_host::runtime::psbc_web::extend_loading_commands(app, &mut loading);
        let mut listed_ids: Option<std::collections::HashSet<&'static str>> = None;
        for c in loading {
            let Some(name) = c.slash else { continue };
            if !offered(app, &c) { continue; }
            if listed_ids.get_or_insert_with(|| {
                let mut set = std::collections::HashSet::new();
                for (_, p) in app.plugins.listed() { set.extend(p.half.contribs.borrow().commands.iter().map(|l| l.key)); }
                set
            }).contains(c.id) { continue; }
            let default_chord = c.keybind.as_ref().and_then(|k| k.chords().first().copied());
            out.push(SlashCommand { id: c.id, name, aliases: c.slash_aliases.clone(), title: c.title, description: c.description, args: c.slash_args, default_chord });
        }
    }
    out
}

/// The plugins' commands with their optional palette order: the ones offered now (`only_offered`),
/// or every one, as Settings › Shortcuts lists them. Hidden ones come too, marked: the palette
/// leaves them out, and Settings › Shortcuts skips statically hidden argument-taking slash-only
/// commands with no default binding.
pub fn commands(app: &App, only_offered: bool) -> Vec<(Option<i64>, crate::commands::Command)> {
    all(app)
        .into_iter()
        .filter(|c| !only_offered || offered(app, c))
        .map(|c| {
            let slash_only = c.slash_only && c.keybind.is_none() && c.follows.is_none();
            (c.order, crate::commands::Command {
                id: c.id,
                title: c.title,
                description: c.description,
                slash: c.slash,
                complete: None,
                keys: None,
                chord: c.keybind.as_ref().and_then(|k| k.chords().first().copied()),
                keybind: c.keybind,
                section: c.section,
                hidden: c.hidden,
                slash_only,
                follows: c.follows,
                featured: c.featured,
                run: crate::commands::Run::Plugin(c.id),
            })
        })
        .collect()
}
