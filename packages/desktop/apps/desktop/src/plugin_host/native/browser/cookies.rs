//! Native JS bindings for Settings > Browser's sign-in controls over `#286`'s profile cookie
//! store (`browser_pane::cookies::host`). Only the bundled browser plugin's own settings page may
//! call them: never a third-party plugin, and never from an MCP tool's task.

use opencode_plugin_runtime::js::{
    Completer, DirectArgs, HostCtx, JsError, JsResult, Val, arg_bool, arg_str, arg_str_vec, arg_val,
    async_method, method,
};
use rune::Tx;

use super::{App, Dep, cx, scope::TabScope, with_app};

fn require_settings_caller(ctx: &HostCtx<'_>, what: &str) -> JsResult<()> {
    let scope = TabScope::capture(ctx);
    if scope.is_builtin_browser && scope.tool_sid.is_none() && scope.in_flight.is_empty() {
        return Ok(());
    }
    Err(JsError::runtime(format!("{what}: browser.cookies.denied")))
}

pub(super) fn service_methods(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    // `settings.tsx:208-209`: the switch shows the profile's state, and is disabled while it is
    // unknown (an engine without the `#286` cookie store). While the engine is idle, the persisted
    // preference stays live and `BrowserHost` sends `SetShareSignIns` on `Ready { cookies: true }`.
    method(ctx, obj, "ShareSignIns", |ctx, _| {
        require_settings_caller(ctx, "Browser.ShareSignIns")?;
        cx::read(Dep::Browser);
        let state = with_app("Browser.ShareSignIns", |app| {
            let host = &app.workspace_panes.browser.host;
            Ok((!host.engine_caps_known() || host.engine_cookies()).then(|| host.share_sign_ins()))
        })?;
        Ok(state.map_or(Val::NULL, Val::bool))
    });
    // `profile/index.ts:657-661`: turning it off stops every mirror and removes the shared cookies
    // from the remote partitions; the engine does both (`#286` `SetShareSignIns`).
    method(ctx, obj, "SetShareSignIns", |ctx, args| {
        require_settings_caller(ctx, "Browser.SetShareSignIns")?;
        let enabled = arg_bool(args, 0)?;
        with_app("Browser.SetShareSignIns", |app| {
            app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                s.workspace_panes.browser.host.set_share_sign_ins(enabled)
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });
    // `settings.tsx:266` `settings.cookies.count`: the profile's cookies while the engine runs, else null
    // (`cookie_import` reads them again once the count is a few seconds old or the store changed).
    method(ctx, obj, "CookieCount", |ctx, _| {
        require_settings_caller(ctx, "Browser.CookieCount")?;
        cx::read(Dep::Browser);
        let count = with_app("Browser.CookieCount", |app| Ok(app.browser_cookie_count()))?;
        Ok(count.map_or(Val::NULL, |n| Val::num(n as f64)))
    });
    // `Browser.ClearProfileDataAsync()`: every cookie and the open sites' stored data (`cookie_import`).
    async_method(ctx, obj, "ClearProfileDataAsync", clear_profile_data)?;
    // `Browser.ImportCookieFileAsync(title)`: the app shows the picker itself (`cookie_import`).
    async_method(ctx, obj, "ImportCookieFileAsync", import_cookie_file)?;
    // `Browser.ImportSignInsAsync(source, profile, sites?)`: another browser's sign-ins (`cookie_import`).
    async_method(ctx, obj, "ImportSignInsAsync", import_sign_ins)?;
    // `Browser.ListSourceSitesAsync(source, profile)`: the sites the import dialog's "Choose sites" lists.
    async_method(ctx, obj, "ListSourceSitesAsync", list_source_sites)?;
    // `Browser.EndPasskeyNotice(tabId)`: the import a page's passkey notice opened brought cookies,
    // so the notice goes (`panel.tsx:611-614` `answerNotice(..., true)`).
    method(ctx, obj, "EndPasskeyNotice", |ctx, args| {
        require_settings_caller(ctx, "Browser.EndPasskeyNotice")?;
        let id = arg_str(ctx, args, 0)?;
        let Ok(id) = id.parse::<u64>() else {
            return Ok(Val::UNDEFINED);
        };
        with_app("Browser.EndPasskeyNotice", |app| {
            app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                s.workspace_panes.browser.host.dismiss_blocked_guard_notice(id)
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });
    Ok(())
}

fn clear_profile_data(ctx: &mut HostCtx<'_>, _args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    require_settings_caller(ctx, "Browser.ClearProfileDataAsync")?;
    with_app("Browser.ClearProfileDataAsync", |app| {
        app.later(Box::new(move |s: &mut App, _: &mut Tx| s.start_profile_clear(done)));
        Ok(())
    })
}

fn import_cookie_file(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let title = arg_str(ctx, args, 0)?;
    require_settings_caller(ctx, "Browser.ImportCookieFileAsync")?;
    with_app("Browser.ImportCookieFileAsync", |app| {
        app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
            s.start_cookie_file_import(title, done, tx)
        }));
        Ok(())
    })
}

fn import_sign_ins(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let source = arg_str(ctx, args, 0)?;
    let profile = arg_str(ctx, args, 1)?;
    let sites = if arg_val(args, 2).is_nullish() {
        None
    } else {
        Some(arg_str_vec(ctx, args, 2)?)
    };
    require_settings_caller(ctx, "Browser.ImportSignInsAsync")?;
    with_app("Browser.ImportSignInsAsync", |app| {
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            s.start_browser_import(source, profile, sites, done)
        }));
        Ok(())
    })
}

fn list_source_sites(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let source = arg_str(ctx, args, 0)?;
    let profile = arg_str(ctx, args, 1)?;
    require_settings_caller(ctx, "Browser.ListSourceSitesAsync")?;
    with_app("Browser.ListSourceSitesAsync", |app| {
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            s.start_source_sites(source, profile, done)
        }));
        Ok(())
    })
}
