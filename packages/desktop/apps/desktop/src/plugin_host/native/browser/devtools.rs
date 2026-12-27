//! `BrowserTab`'s DevTools-backed async methods (`DevtoolsAsync`, `SiteCookiesAsync`,
//! `ClearSiteAsync`, plus `ClearCacheAsync` in `chrome`), their `PendingDevtools` poll drain,
//! and shared JS bridge helpers for `plugin_host::native::browser`.

use std::time::Duration;

use browser_pane::EngineStatus;
use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_opt_str, arg_str, arg_val,
    json_into_data, map, method,
};
use rune::Tx;
use rune::time::Instant;

use super::{App, scope, with_app};

/// How long a DevTools call may take before it fails.
const DEVTOOLS_TIMEOUT: Duration = Duration::from_secs(10);

/// Queues `f` on the next poll frame via `with_app` + `app.later`.
pub(super) fn app_later(
    what: &str,
    f: impl FnOnce(&mut App, &mut Tx) + Send + 'static,
) -> JsResult<()> {
    with_app(what, |app| {
        app.later(Box::new(f));
        Ok(())
    })
}

/// Whether the caller is the built-in `browser` plugin's UI outside any MCP tool coroutine
/// (strict: also rejects when any MCP tool is in flight, preventing `task.spawn` escapes).
pub(super) fn is_builtin_user(ctx: &HostCtx<'_>) -> bool {
    let sc = scope::TabScope::capture(ctx);
    sc.is_builtin_browser && sc.tool_sid.is_none() && sc.in_flight.is_empty()
}

/// Whether the caller is the built-in `browser` plugin outside an MCP tool coroutine.
pub(super) fn is_builtin_chrome(ctx: &HostCtx<'_>) -> bool {
    let sc = scope::TabScope::capture(ctx);
    sc.is_builtin_browser && sc.tool_sid.is_none()
}

pub(super) fn require_builtin_browser(ctx: &HostCtx<'_>, what: &str) -> JsResult<()> {
    is_builtin_user(ctx)
        .then_some(())
        .ok_or_else(|| JsError::runtime(format!("{what} is restricted to the built-in browser.")))
}

pub(super) fn builtin_method(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &'static str,
    what: &'static str,
    f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>, &str) -> JsResult<Val> + 'static,
) {
    method(ctx, obj, name, move |ctx, args| {
        require_builtin_browser(ctx, what)?;
        f(ctx, args, what)
    });
}

/// Registers a read-only `Browser.*` method allowed for the built-in `browser` plugin when no MCP
/// tool is in flight, or synchronously while rendering its own UI surface (never inside an MCP
/// tool coroutine, `task.spawn`, or a post-`await` continuation).
pub(super) fn builtin_render_method(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &'static str,
    what: &'static str,
    f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>, &str) -> JsResult<Val> + 'static,
) {
    method(ctx, obj, name, move |ctx, args| {
        let sc = scope::TabScope::capture(ctx);
        let allowed = sc.is_builtin_browser
            && sc.tool_sid.is_none()
            && (sc.in_flight.is_empty() || super::cx::rendering().as_deref() == Some("browser"));
        if !allowed {
            return Err(JsError::runtime(format!("{what} is restricted to the built-in browser.")));
        }
        f(ctx, args, what)
    });
}

/// Why the engine can't take a DevTools call now (only on the engine-down path).
#[cold]
#[inline(never)]
fn not_running(status: &EngineStatus) -> String {
    let app = crate::launch::window_title();
    match status {
        EngineStatus::Unsupported => format!("The browser isn't available on this platform yet in {app}"),
        EngineStatus::NotInstalled | EngineStatus::Downloading { .. } | EngineStatus::Verifying | EngineStatus::Paused(_) => {
            format!("Browser engine isn't installed yet in {app}")
        }
        EngineStatus::Failed(err) => format!("Browser engine failed to start: {err}"),
        _ => "Browser engine is still starting; try again in a moment".to_owned(),
    }
}

/// Completes any pending DevTools calls that received a reply, lost the engine, or timed out.
pub(super) fn poll_pending(app: &mut App, now: Instant, connected: bool) -> bool {
    let b_u = rune::Tracked::untracked(&app.workspace_panes.browser);
    if b_u.devtools.is_empty()
        || (connected
            && !b_u.host.has_ready_cdp_responses()
            && !b_u.devtools.values().any(|p| p.deadline <= now))
    {
        return false;
    }
    let b = &mut app.workspace_panes.browser;
    let err = |m: String| map([("error", Data::String(m))]);
    let mut changed = false;
    let requests: Vec<u64> = b.devtools.keys().copied().collect();
    for request in requests {
        let answer = match b.host.take_cdp_response(request) {
            Some(Ok(v)) => map([("result", json_into_data(v))]),
            Some(Err(e)) => err(e["message"].as_str().map(str::to_owned).unwrap_or_else(|| e.to_string())),
            None if !connected => err(not_running(&b.host.status())),
            None if b.devtools.get(&request).is_some_and(|p| p.deadline <= now) => {
                err("Browser command timed out".into())
            }
            None => continue,
        };
        if let Some(pending) = b.devtools.remove(&request) {
            pending.done.complete(answer);
            changed = true;
        }
    }
    changed
}

/// Shared preflight + `PendingDevtools` registration for DevTools-backed tab operations.
pub(super) fn run_devtools_tab_op(
    ctx: &HostCtx<'_>,
    what: &'static str,
    id: String,
    done: Completer,
    is_dialog: bool,
    dispatch: impl FnOnce(&mut App, u64, &scope::TabScope) -> Result<u64, String> + Send + 'static,
) -> JsResult<()> {
    let scope = scope::TabScope::capture(ctx);
    app_later(what, move |s, _| {
        let failed = |message: String| map([("error", Data::String(message))]);
        let Some(id) = id.parse::<u64>().ok().filter(|&id| s.workspace_panes.browser.host.tab(id).is_some()) else {
            return done.complete(failed(format!("No browser tab with tabID {id}")));
        };
        if let Err(err) = scope.check_tab(s, id, true) {
            return done.complete(failed(err));
        }
        if let Some(res) = s.workspace_panes.browser.host.tab(id).map(|t| t.residency())
            && matches!(res, browser_pane::TabResidency::Hibernated { .. } | browser_pane::TabResidency::Waking)
        {
            if res.is_hibernated() && !s.wake_browser_tab(id, s.active_browser_tab_id() == Some(id)) {
                return done.complete(failed("Browser tab could not be woken.".to_owned()));
            }
            return done.complete(failed("Tab is waking; retry once loaded.".to_owned()));
        }
        if !s.workspace_panes.browser.host.has_live_sidecar() {
            return done.complete(failed(not_running(&s.workspace_panes.browser.host.status())));
        }
        match dispatch(s, id, &scope) {
            Ok(request) => {
                s.workspace_panes.browser.devtools.insert(
                    request,
                    crate::surfaces::browser::PendingDevtools {
                        done,
                        deadline: Instant::now() + DEVTOOLS_TIMEOUT,
                        tab_id: id,
                        is_dialog,
                    },
                );
            }
            Err(err) => done.complete(failed(err)),
        }
    })
}

/// Deepest nesting converted by `obj_val_to_json`, matching `Data::from_val`.
const MAX_JSON_DEPTH: usize = 64;
/// Maximum values visited by `obj_val_to_json`, matching `Data::from_val`.
const MAX_JSON_VALUES: usize = 65_536;

/// Converts a live JS [`Val`] directly to a JSON object (or `{}` for non-objects), matching
/// `Data::from_val(ctx, val).to_json()` without allocating an intermediate `Data` tree or
/// `BTreeMap` nodes.
fn obj_val_to_json(ctx: &HostCtx<'_>, val: Val) -> serde_json::Value {
    if !ctx.is_plain_object(val) {
        return serde_json::Value::Object(serde_json::Map::new());
    }
    let mut budget = MAX_JSON_VALUES;
    val_to_json_inner(ctx, val, 0, &mut budget)
}

fn val_to_json_inner(ctx: &HostCtx<'_>, v: Val, depth: usize, budget: &mut usize) -> serde_json::Value {
    use serde_json::Value as J;
    if *budget == 0 {
        return J::Null;
    }
    *budget -= 1;
    if v.is_nullish() {
        return J::Null;
    }
    if let Some(b) = v.as_bool() {
        return J::Bool(b);
    }
    if let Some(i) = v.as_i64() {
        return J::from(i);
    }
    if let Some(n) = v.as_f64() {
        return serde_json::Number::from_f64(n).map_or(J::Null, J::Number);
    }
    if let Some(s) = ctx.as_str(v) {
        return J::String(s);
    }
    if let Some(bytes) = ctx.as_bytes(v) {
        return J::Array(bytes.into_iter().map(J::from).collect());
    }
    if depth >= MAX_JSON_DEPTH {
        return J::Null;
    }
    if let Some(len) = ctx.array_len(v) {
        let mut items = Vec::with_capacity(len.min(*budget).min(1024));
        for i in 0..len {
            if *budget == 0 {
                break;
            }
            let elem = ctx.array_get(v, i).unwrap_or(Val::UNDEFINED);
            items.push(val_to_json_inner(ctx, elem, depth + 1, budget));
        }
        return J::Array(items);
    }
    if ctx.is_object(v) {
        let mut fields = serde_json::Map::new();
        ctx.obj_for_each(v, |k, val| {
            if *budget == 0 || val.is_undefined() || ctx.is_fn(val) {
                return;
            }
            fields.insert(k.to_owned(), val_to_json_inner(ctx, val, depth + 1, budget));
        });
        fields.sort_keys();
        return J::Object(fields);
    }
    J::Null
}

/// Sends the allow-listed DevTools command on the next poll; `poll` answers it with `{ result }`,
/// or with `{ error }` when the policy or engine refused it, isn't running, or took too long.
pub(super) fn devtools(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let id = arg_str(ctx, args, 0)?;
    let cdp = arg_str(ctx, args, 1)?;
    let raw_params = arg_val(args, 2);
    let target = arg_opt_str(ctx, args, 3)?;
    let params = obj_val_to_json(ctx, raw_params);
    let is_dialog = cdp == "Page.handleJavaScriptDialog";
    run_devtools_tab_op(ctx, "BrowserTab.DevtoolsAsync", id, done, is_dialog, move |s, id, scope| {
        // Every `BrowserTab.DevtoolsAsync` caller (agent MCP tools and third-party JS plugins)
        // marks the tab controlled so OS file choosers, HTTP auth, and permissions stay guarded.
        let driver = scope.driver(s).unwrap_or(browser_pane::TabDriver::Agent);
        let is_agent = matches!(driver, browser_pane::TabDriver::Agent);
        s.workspace_panes.browser.host.set_tab_driver(id, driver);
        if is_agent {
            s.mark_browser_tab_unseen(id);
        }
        if !is_dialog && s.workspace_panes.browser.host.tab(id).is_some_and(|t| t.prompts.dialog.open().is_some()) {
            return Err(format!(
                "[browser.dialog_open] A JavaScript dialog is open in tab {id}. Answer or dismiss the dialog before continuing."
            ));
        }
        s.workspace_panes.browser.host.freeze_tab(id, false);
        s.workspace_panes.browser.host.send_cdp(id, cdp, params, target)
    })
}

/// The tab's site's cookie count (Site settings), answered by `poll` as a DevTools call is.
pub(super) fn site_cookies(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let id = arg_str(ctx, args, 0)?;
    run_devtools_tab_op(ctx, "BrowserTab.SiteCookiesAsync", id, done, false, |s, id, _| {
        s.workspace_panes.browser.host.freeze_tab(id, false);
        s.workspace_panes.browser.host.site_cookies(id)
    })
}

/// Clears the tab's site's storage and cookies (Site settings), answered by `poll` as a DevTools call is.
pub(super) fn clear_site(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let id = arg_str(ctx, args, 0)?;
    run_devtools_tab_op(ctx, "BrowserTab.ClearSiteAsync", id, done, false, |s, id, scope| {
        scope.mark_tab_driven(s, id);
        s.workspace_panes.browser.host.freeze_tab(id, false);
        s.workspace_panes.browser.host.clear_site(id)
    })
}
