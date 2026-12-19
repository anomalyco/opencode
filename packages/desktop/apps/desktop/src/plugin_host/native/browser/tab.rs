//! `BrowserTab` JS handle builder and per-VM cached async wrappers.

use browser_pane::BrowserTab;
use opencode_plugin_runtime::js::{
    Data, HostCtx, JsError, JsResult, JsVal, Val, arg_opt_bool, arg_opt_decode, arg_opt_f64,
    arg_str, call_fn_val, data_to_val, json_to_data, method,
};
use rune::Tx;

use super::super::{opt_str_val, set_str_field};
use super::{App, Dep, chrome, cx, devtools, scope, viewport, with_app};

const TAB_ASYNCS_WRAPPER: &str = r#"
return (function(rawDevtools, rawSiteCookies, rawClearSite, rawClearCache) {
  function unwrap(p) {
    return p.then(function(r) {
      if (r && r.error) throw new Error(r.error);
      return r ? r.result : null;
    });
  }
  return {
    devtools(id, method, params, target) { return unwrap(rawDevtools(id, method, params, target)); },
    siteCookies(id) {
      return unwrap(rawSiteCookies(id)).then(function(res) {
        return (res && typeof res === "object" && typeof res.cookies === "number") ? res.cookies : 0;
      });
    },
    clearSite(id) { return unwrap(rawClearSite(id)).then(function() {}); },
    clearCache(id) { return unwrap(rawClearCache(id)).then(function() {}); },
  };
});
"#;

/// Per-VM cached async wrapper functions for `BrowserTab` handles so repeated `Browser.Get` /
/// `Browser.Tabs` calls reuse the compiled Promise error wrappers without re-evaluating JS.
#[derive(Clone)]
struct BrowserTabAsyncs {
    devtools: JsVal,
    site_cookies: JsVal,
    clear_site: JsVal,
    clear_cache: JsVal,
    read_file: JsVal,
}

fn tab_asyncs(ctx: &mut HostCtx<'_>) -> JsResult<BrowserTabAsyncs> {
    if let Some(existing) = ctx.get_user_data::<BrowserTabAsyncs>() {
        return Ok(existing);
    }
    use opencode_plugin_runtime::js::tracked_async_fn;
    let raw_devtools = tracked_async_fn(ctx, "BrowserTab.DevtoolsAsync", devtools::devtools)?;
    let raw_site_cookies = tracked_async_fn(ctx, "BrowserTab.SiteCookiesAsync", devtools::site_cookies)?;
    let raw_clear_site = tracked_async_fn(ctx, "BrowserTab.ClearSiteAsync", devtools::clear_site)?;
    let raw_clear_cache = tracked_async_fn(ctx, "BrowserTab.ClearCacheAsync", chrome::clear_cache)?;
    let raw_read_file = tracked_async_fn(ctx, "BrowserTab.ReadFileAsync", chrome::read_file)?;
    let wrapped = opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=BrowserTab.asyncs",
        TAB_ASYNCS_WRAPPER,
        &[raw_devtools, raw_site_cookies, raw_clear_site, raw_clear_cache],
    )?;
    let pin = |ctx: &mut HostCtx<'_>, v: Val, name: &str| -> JsResult<JsVal> {
        JsVal::pin(ctx, v)
            .ok_or_else(|| JsError::runtime(format!("BrowserTab: failed to pin {name}")))
    };
    let pin_prop = |ctx: &mut HostCtx<'_>, name: &str| -> JsResult<JsVal> {
        pin(ctx, ctx.obj_get_str(wrapped, name).unwrap_or(Val::UNDEFINED), name)
    };
    let built = BrowserTabAsyncs {
        devtools: pin_prop(ctx, "devtools")?,
        site_cookies: pin_prop(ctx, "siteCookies")?,
        clear_site: pin_prop(ctx, "clearSite")?,
        clear_cache: pin_prop(ctx, "clearCache")?,
        read_file: pin(ctx, raw_read_file, "readFile")?,
    };
    ctx.set_user_data(built.clone());
    Ok(built)
}

pub(super) fn tab_of(app: &App, id: u64) -> Option<&BrowserTab> {
    app.workspace_panes.browser.host.tab(id)
}

/// Queues `f` for page `id` on the next poll, if it's still open and owned by the caller's session.
/// Marks the tab controlled before invoking `f` whenever an MCP tool or third-party plugin drives it.
pub(super) fn later(
    ctx: &HostCtx<'_>,
    id: u64,
    what: &str,
    f: impl FnOnce(&mut App, u64, &mut Tx) + Send + 'static,
) -> JsResult<()> {
    let scope = scope::TabScope::capture(ctx);
    let mark_driven = scope::TabScope::marks_tab_driven(what);
    with_app(what, |app| {
        scope.check_tab(app, id, true).map_err(JsError::runtime)?;
        app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
            if tab_of(s, id).is_some() && scope.check_tab(s, id, true).is_ok() {
                tx.instant();
                if mark_driven {
                    scope.mark_tab_driven(s, id);
                }
                f(s, id, tx);
            }
        }));
        Ok(())
    })
}

pub(super) fn read_tab<R>(
    ctx: &HostCtx<'_>,
    id: u64,
    what: &str,
    f: impl FnOnce(&App, u64) -> JsResult<R>,
) -> JsResult<R> {
    cx::read(Dep::Browser);
    let scope = scope::TabScope::capture(ctx);
    with_app(what, |app| {
        scope.check_tab(app, id, false).map_err(JsError::runtime)?;
        f(app, id)
    })
}

pub(super) fn tab_getter<R>(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    id: u64,
    name: &'static str,
    read: impl Fn(&App, u64) -> R + 'static,
    encode: impl Fn(&mut HostCtx<'_>, R) -> Val + 'static,
) {
    let what = format!("BrowserTab.{name}");
    method(ctx, obj, name, move |ctx, _| {
        let val = read_tab(ctx, id, &what, |app, id| Ok(read(app, id)))?;
        Ok(encode(ctx, val))
    });
}

pub(super) fn reload_tab(s: &mut App, id: u64, ignore_cache: bool) {
    crate::surfaces::browser::rpc::wake_tab_suspended(s, id);
    s.workspace_panes.browser.host.clear_refusal(id);
    s.workspace_panes.browser.proxy_wake_tried.remove(&id);
    if tab_of(s, id).is_some_and(|t| t.residency().is_hibernated()) {
        s.wake_browser_tab(id, s.active_browser_tab_id() == Some(id));
        return;
    }
    s.ensure_preview_binding(id);
    if ignore_cache {
        s.workspace_panes.browser.host.reload_ignore_cache(id);
    } else {
        s.workspace_panes.browser.host.reload(id);
    }
}

/// Builds a `BrowserTab` JS handle for page `id`.
pub(super) fn tab(ctx: &mut HostCtx<'_>, id: u64) -> JsResult<Val> {
    let asyncs = tab_asyncs(ctx)?;
    let obj = ctx.new_object(42);
    let id_str = id.to_string();
    set_str_field(ctx, obj, "Id", &id_str);

    method(ctx, obj, "IsOpen", move |ctx, _| {
        cx::read(Dep::Browser);
        let scope = scope::TabScope::capture(ctx);
        let open = with_app("BrowserTab.IsOpen", |app| {
            Ok(tab_of(app, id).is_some() && scope.check_tab(app, id, false).is_ok())
        })?;
        Ok(Val::bool(open))
    });
    let str_fields: [(&str, fn(&BrowserTab) -> &str); 2] = [
        ("Url", |t| &t.url),
        ("Title", |t| &t.title),
    ];
    for (name, get) in str_fields {
        let what = format!("BrowserTab.{name}");
        method(ctx, obj, name, move |ctx, _| {
            let s = read_tab(ctx, id, &what, |app, id| Ok(tab_of(app, id).map(get).unwrap_or_default().to_owned()))?;
            Ok(ctx.new_str(&s))
        });
    }
    let bool_fields: [(&str, fn(&BrowserTab) -> bool); 4] = [
        ("Loading", |t| t.loading),
        ("CanGoBack", |t| t.can_go_back),
        ("CanGoForward", |t| t.can_go_forward),
        ("Inspecting", |t| t.inspecting),
    ];
    for (name, get) in bool_fields {
        method(ctx, obj, name, move |ctx, _| {
            Ok(Val::bool(read_tab(ctx, id, "BrowserTab", |app, id| Ok(tab_of(app, id).is_some_and(get)))?))
        });
    }
    tab_getter(ctx, obj, id, "LoadError", |a, id| tab_of(a, id).and_then(|t| t.load_error.clone()), |c, v| opt_str_val(c, v.as_deref()));
    tab_getter(
        ctx,
        obj,
        id,
        "PreviewKind",
        |a, id| {
            tab_of(a, id).and_then(|t| t.preview).map(|k| match k {
                browser_pane::PreviewKindTag::Local => "local",
                browser_pane::PreviewKindTag::Remote => "remote",
                browser_pane::PreviewKindTag::Artifact => "artifact",
            })
        },
        opt_str_val,
    );
    tab_getter(
        ctx,
        obj,
        id,
        "Refusal",
        |app, id| {
            // The engine and the address check know no workspace roots (files open as previews),
            // so translate refusal codes to match what this session's folder actually allows.
            tab_of(app, id).and_then(|t| t.refusal.clone()).map(|code| {
                let (owner_srv, sid) = app.browser_tab_owner(id).unzip();
                let offers = app.browser_offers_workspace_for(owner_srv, sid, None);
                if code == "browser.address.web" && offers {
                    "browser.address.workspace".to_owned()
                } else if code == "browser.address.workspace" && !offers {
                    app.broad_workspace_refusal_for(owner_srv, sid, None)
                        .map_or("browser.address.web", browser_pane::policy::Refusal::code)
                        .to_owned()
                } else {
                    code
                }
            })
        },
        |c, v| opt_str_val(c, v.as_deref()),
    );
    tab_getter(ctx, obj, id, "Rejected", |a, id| tab_of(a, id).map_or(0i64, |t| t.rejected as i64), |_, n| Val::from(n));
    tab_getter(
        ctx,
        obj,
        id,
        "Files",
        |a, id| {
            tab_of(a, id)
                .map(|t| t.files.iter().map(|f| json_to_data(&chrome::file_json(f))).collect())
                .unwrap_or_default()
        },
        |c, files| data_to_val(c, &Data::List(files)),
    );
    tab_getter(ctx, obj, id, "Zoom", |a, id| tab_of(a, id).map_or(1.0, |t| t.zoom), |_, z| Val::num(z));
    viewport::methods(ctx, obj, id)?;
    chrome::tab_methods(ctx, obj, id)?;

    method(ctx, obj, "Navigate", move |ctx, args| {
        let url = arg_str(ctx, args, 0)?;
        let cap = scope::TabScope::capture(ctx);
        later(ctx, id, "BrowserTab:Navigate", move |s, id, _| {
            cap.mark_tab_driven(s, id);
            let agent = cap.driver(s).is_some();
            let owner = s.browser_tab_owner(id).map(|(k, sid)| (k.clone(), sid.to_owned()));
            let resolved = browser_pane::resolve_address(&url);
            if !cap.is_builtin_browser
                && !matches!(
                    s.resolve_preview_target_for(
                        owner.as_ref().map(|(k, _)| k),
                        owner.as_ref().map(|(_, sid)| sid.as_str()),
                        None,
                        &resolved,
                        true,
                    ),
                    crate::browser::preview::PreviewTarget::NotPreview
                )
            {
                s.workspace_panes.browser.host.set_mock_refusal(id, "browser.address.web");
                return;
            }
            s.navigate_browser_tab_with_agent(id, &url, agent);
        })?;
        Ok(Val::UNDEFINED)
    });
    for name in ["Back", "Forward", "Reload", "Stop"] {
        method(ctx, obj, name, move |ctx, _| {
            let cap = scope::TabScope::capture(ctx);
            later(ctx, id, "BrowserTab", move |s, id, _| {
                let is_agent = matches!(cap.driver(s), Some(browser_pane::TabDriver::Agent));
                let before_takeovers = if is_agent && name != "Stop" {
                    crate::surfaces::browser::rpc::tab_user_takeovers(s, id)
                } else {
                    0
                };
                if name == "Reload" {
                    reload_tab(s, id, false);
                    if is_agent {
                        crate::surfaces::browser::rpc::note_agent_nav(s, id, before_takeovers);
                    }
                    return;
                }
                let host = &mut s.workspace_panes.browser.host;
                if name != "Stop" {
                    host.clear_refusal(id);
                }
                match name {
                    "Back" => host.back(id),
                    "Forward" => host.forward(id),
                    _ => host.stop(id),
                }
                if is_agent && name != "Stop" {
                    crate::surfaces::browser::rpc::note_agent_nav(s, id, before_takeovers);
                }
            })?;
            Ok(Val::UNDEFINED)
        });
    }
    method(ctx, obj, "SetZoom", move |ctx, args| {
        let step = match arg_str(ctx, args, 0)?.as_str() {
            "in" => 1,
            "out" => -1,
            "reset" => 0,
            other => return Err(JsError::runtime(format!("BrowserTab.SetZoom: unknown direction {other:?}"))),
        };
        later(ctx, id, "BrowserTab:SetZoom", move |s, id, _| s.workspace_panes.browser.host.step_zoom(id, step))?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Inspect", move |ctx, args| {
        let enabled = arg_opt_bool(args, 0)?;
        later(ctx, id, "BrowserTab:Inspect", move |s, id, _| {
            let on = tab_of(s, id).is_some_and(|t| t.inspecting);
            if enabled.is_none_or(|want| want != on) {
                s.workspace_panes.browser.host.toggle_inspect(id);
            }
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Highlight", move |ctx, args| {
        let node = arg_opt_f64(args, 0)?;
        later(ctx, id, "BrowserTab:Highlight", move |s, id, _| {
            s.workspace_panes.browser.host.highlight_node(id, node.map(|n| n as i64));
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Show", move |ctx, args| {
        let o: opencode_plugin_spec::BrowserShowOptions = arg_opt_decode(ctx, args, 0, "BrowserShowOptions")?;
        let scope = scope::TabScope::capture(ctx);
        later(ctx, id, "BrowserTab:Show", move |s, id, tx| {
            let Some(sid) = scope.target_session(s, o.session_id.as_deref()) else { return };
            let (srv, owner) = s
                .browser_tab_owner(id)
                .map(|(k, sid)| (k.clone(), sid.to_owned()))
                .unwrap_or_else(|| (crate::servers::runtime::active(s).clone(), sid));
            s.show_pane_tab(tx, |s| {
                s.register_existing_browser_tab_for_owner(&srv, &owner, id, o.background != Some(true));
                if srv == *crate::servers::runtime::active(s) {
                    s.workspace_panes.browser.host.focus_tab(id);
                }
            });
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Close", move |ctx, _| {
        later(ctx, id, "BrowserTab:Close", |s, id, tx| {
            match s
                .browser_tab_owner(id)
                .map(|(k, sid)| (k.clone(), sid.to_owned()))
                .or_else(|| s.active_session_id().map(|sid| (crate::servers::runtime::active(s).clone(), sid.to_owned())))
            {
                Some((srv, sid)) => s.close_browser_tab_for_session_on(&srv, &sid, id, tx),
                None => s.forget_browser_tab(id),
            }
        })?;
        Ok(Val::UNDEFINED)
    });

    for (name, func, argc) in [
        ("ClearCacheAsync", asyncs.clear_cache, 0),
        ("DevtoolsAsync", asyncs.devtools, 3),
        ("SiteCookiesAsync", asyncs.site_cookies, 0),
        ("ClearSiteAsync", asyncs.clear_site, 0),
        ("ReadFileAsync", asyncs.read_file, 1),
    ] {
        let id_s = id_str.clone();
        method(ctx, obj, name, move |ctx, args| {
            let target = func.val(ctx);
            let mut argv = [Val::UNDEFINED; 4];
            argv[0] = ctx.new_str(&id_s);
            for (i, slot) in argv[1..=argc].iter_mut().enumerate() {
                *slot = args.get(i);
            }
            call_fn_val(ctx, target, Val::UNDEFINED, &argv[..=argc])
        });
    }
    Ok(obj)
}
