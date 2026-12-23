//! Native JS bindings for Settings > Browser's sign-in controls over `#286`'s profile cookie
//! store (`browser_pane::cookies::host`). Only the bundled browser plugin's own settings page may
//! call them: never a third-party plugin, and never from an MCP tool's task.

use opencode_plugin_runtime::js::{
    Completer, DirectArgs, HostCtx, JsError, JsResult, Val, arg_bool, arg_str, arg_str_vec, arg_val,
    async_method, method,
};
use rune::Tx;

use super::{App, Dep, app_later, cx, is_builtin_user, with_app};

fn require_settings_caller(ctx: &HostCtx<'_>, what: &str) -> JsResult<()> {
    is_builtin_user(ctx)
        .then_some(())
        .ok_or_else(|| JsError::runtime(format!("{what}: browser.cookies.denied")))
}

fn settings_method(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &'static str,
    what: &'static str,
    f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>, &str) -> JsResult<Val> + 'static,
) {
    method(ctx, obj, name, move |ctx, args| {
        require_settings_caller(ctx, what)?;
        f(ctx, args, what)
    });
}

fn settings_async<A: Send + 'static>(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &'static str,
    what: &'static str,
    parse: fn(&mut HostCtx<'_>, DirectArgs<'_>) -> JsResult<A>,
    run: fn(&mut App, A, Completer, &mut Tx),
) -> JsResult<()> {
    async_method(ctx, obj, name, move |ctx, args, done| {
        let parsed = parse(ctx, args)?;
        require_settings_caller(ctx, what)?;
        app_later(what, move |s, tx| run(s, parsed, done, tx))
    })
}

pub(super) fn service_methods(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    // `settings.tsx:208-209`: the switch shows the profile's state, and is disabled while it is
    // unknown (an engine without the `#286` cookie store). While the engine is idle, the persisted
    // preference stays live and `BrowserHost` sends `SetShareSignIns` on `Ready { cookies: true }`.
    settings_method(ctx, obj, "ShareSignIns", "Browser.ShareSignIns", |_, _, what| {
        cx::read(Dep::Browser);
        let state = with_app(what, |app| {
            let host = &app.workspace_panes.browser.host;
            Ok((!host.engine_caps_known() || host.engine_cookies()).then(|| host.share_sign_ins()))
        })?;
        Ok(state.map_or(Val::NULL, Val::bool))
    });
    // `profile/index.ts:657-661`: turning it off stops every mirror and removes the shared cookies
    // from the remote partitions; the engine does both (`#286` `SetShareSignIns`).
    settings_method(ctx, obj, "SetShareSignIns", "Browser.SetShareSignIns", |_, args, what| {
        let enabled = arg_bool(args, 0)?;
        app_later(what, move |s, _| s.workspace_panes.browser.host.set_share_sign_ins(enabled))?;
        Ok(Val::UNDEFINED)
    });
    // `settings.tsx:266` `settings.cookies.count`: the profile's cookies while the engine runs, else null.
    settings_method(ctx, obj, "CookieCount", "Browser.CookieCount", |_, _, what| {
        cx::read(Dep::Browser);
        let count = with_app(what, |app| Ok(app.browser_cookie_count()))?;
        Ok(count.map_or(Val::NULL, |n| Val::num(n as f64)))
    });
    settings_async(ctx, obj, "ClearProfileDataAsync", "Browser.ClearProfileDataAsync", |_, _| Ok(()), |s, (), done, _| {
        s.start_profile_clear(done)
    })?;
    settings_async(ctx, obj, "ImportCookieFileAsync", "Browser.ImportCookieFileAsync", |ctx, args| arg_str(ctx, args, 0), |s, title, done, tx| {
        s.start_cookie_file_import(title, done, tx)
    })?;
    settings_async(
        ctx,
        obj,
        "ImportSignInsAsync",
        "Browser.ImportSignInsAsync",
        |ctx, args| {
            let source = arg_str(ctx, args, 0)?;
            let profile = arg_str(ctx, args, 1)?;
            let sites = (!arg_val(args, 2).is_nullish())
                .then(|| arg_str_vec(ctx, args, 2))
                .transpose()?;
            Ok((source, profile, sites))
        },
        |s, (source, profile, sites), done, _| s.start_browser_import(source, profile, sites, done),
    )?;
    settings_async(
        ctx,
        obj,
        "ListSourceSitesAsync",
        "Browser.ListSourceSitesAsync",
        |ctx, args| Ok((arg_str(ctx, args, 0)?, arg_str(ctx, args, 1)?)),
        |s, (source, profile), done, _| s.start_source_sites(source, profile, done),
    )?;
    // `Browser.EndPasskeyNotice(tabId)`: dismisses passkey notice after cookies are imported (`panel.tsx:611-614`).
    settings_method(ctx, obj, "EndPasskeyNotice", "Browser.EndPasskeyNotice", |ctx, args, what| {
        if let Ok(id) = arg_str(ctx, args, 0)?.parse::<u64>() {
            app_later(what, move |s, _| s.workspace_panes.browser.host.dismiss_blocked_guard_notice(id))?;
        }
        Ok(Val::UNDEFINED)
    });
    Ok(())
}
