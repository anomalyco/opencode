//! `BrowserTab` JS handle builder and per-VM cached async wrappers.

use opencode_plugin_runtime::js::{
    Data, HostCtx, JsError, JsResult, JsVal, Val, arg_opt_bool, arg_opt_decode, arg_opt_f64,
    arg_str, call_fn_val, data_to_val, json_to_data, method,
};
use rune::Tx;

use super::super::{opt_str_val, set_str_field};
use super::{App, Dep, chrome, cx, devtools, scope, viewport, with_app};

const TAB_ASYNCS_WRAPPER: &str = r#"
return (function(rawDevtools, rawSiteCookies, rawClearSite, rawClearCache) {
  return {
    devtools(id, method, params, target) {
      return rawDevtools(id, method, params, target).then(function(r) {
        if (r && r.error) throw new Error(r.error);
        return r ? r.result : null;
      });
    },
    siteCookies(id) {
      return rawSiteCookies(id).then(function(r) {
        if (r && r.error) throw new Error(r.error);
        const res = r ? r.result : null;
        return (res && typeof res === "object" && typeof res.cookies === "number") ? res.cookies : 0;
      });
    },
    clearSite(id) {
      return rawClearSite(id).then(function(r) {
        if (r && r.error) throw new Error(r.error);
      });
    },
    clearCache(id) {
      return rawClearCache(id).then(function(r) {
        if (r && r.error) throw new Error(r.error);
      });
    },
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
    let raw_devtools = ctx.async_fn("BrowserTab.DevtoolsAsync", |ctx, args, done| {
        devtools::devtools(ctx, args, done).map_err(|e| e.to_val(ctx))
    });
    let raw_site_cookies = ctx.async_fn("BrowserTab.SiteCookiesAsync", |ctx, args, done| {
        devtools::site_cookies(ctx, args, done).map_err(|e| e.to_val(ctx))
    });
    let raw_clear_site = ctx.async_fn("BrowserTab.ClearSiteAsync", |ctx, args, done| {
        devtools::clear_site(ctx, args, done).map_err(|e| e.to_val(ctx))
    });
    let raw_clear_cache = ctx.async_fn("BrowserTab.ClearCacheAsync", |ctx, args, done| {
        chrome::clear_cache(ctx, args, done).map_err(|e| e.to_val(ctx))
    });
    let raw_read_file = ctx.async_fn("BrowserTab.ReadFileAsync", |ctx, args, done| {
        chrome::read_file(ctx, args, done).map_err(|e| e.to_val(ctx))
    });
    let wrapped = opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=BrowserTab.asyncs",
        TAB_ASYNCS_WRAPPER,
        &[raw_devtools, raw_site_cookies, raw_clear_site, raw_clear_cache],
    )?;
    let pin = |ctx: &mut HostCtx<'_>, obj: Val, name: &str| -> JsResult<JsVal> {
        let v = ctx.obj_get_str(obj, name).unwrap_or(Val::UNDEFINED);
        JsVal::pin(ctx, v)
            .ok_or_else(|| JsError::runtime(format!("BrowserTab: failed to pin {name}")))
    };
    let built = BrowserTabAsyncs {
        devtools: pin(ctx, wrapped, "devtools")?,
        site_cookies: pin(ctx, wrapped, "siteCookies")?,
        clear_site: pin(ctx, wrapped, "clearSite")?,
        clear_cache: pin(ctx, wrapped, "clearCache")?,
        read_file: JsVal::pin(ctx, raw_read_file)
            .ok_or_else(|| JsError::runtime("BrowserTab: failed to pin readFile"))?,
    };
    ctx.set_user_data(built.clone());
    Ok(built)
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
            if s.workspace_panes.browser.host.tab(id).is_some() && scope.check_tab(s, id, true).is_ok() {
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
            Ok(app.workspace_panes.browser.host.tab(id).is_some()
                && scope.check_tab(app, id, false).is_ok())
        })?;
        Ok(Val::bool(open))
    });
    method(ctx, obj, "Url", move |ctx, _| {
        let u = read_tab(ctx, id, "BrowserTab.Url", |app, id| {
            Ok(app.workspace_panes.browser.host.tab(id).map(|t| t.url.clone()).unwrap_or_default())
        })?;
        Ok(ctx.new_str(&u))
    });
    method(ctx, obj, "Title", move |ctx, _| {
        let t = read_tab(ctx, id, "BrowserTab.Title", |app, id| {
            Ok(app.workspace_panes.browser.host.tab(id).map(|t| t.title.clone()).unwrap_or_default())
        })?;
        Ok(ctx.new_str(&t))
    });
    for (name, field) in [("Loading", 0), ("CanGoBack", 1), ("CanGoForward", 2), ("Inspecting", 3)] {
        method(ctx, obj, name, move |ctx, _| {
            let v = read_tab(ctx, id, "BrowserTab", |app, id| {
                Ok(app
                    .workspace_panes
                    .browser
                    .host
                    .tab(id)
                    .is_some_and(|t| [t.loading, t.can_go_back, t.can_go_forward, t.inspecting][field]))
            })?;
            Ok(Val::bool(v))
        });
    }
    method(ctx, obj, "LoadError", move |ctx, _| {
        let err = read_tab(ctx, id, "BrowserTab.LoadError", |app, id| {
            Ok(app.workspace_panes.browser.host.tab(id).and_then(|t| t.load_error.clone()))
        })?;
        Ok(opt_str_val(ctx, err.as_deref()))
    });
    method(ctx, obj, "PreviewKind", move |ctx, _| {
        let kind = read_tab(ctx, id, "BrowserTab.PreviewKind", |app, id| {
            Ok(app.workspace_panes.browser.host.tab(id).and_then(|t| t.preview).map(|k| match k {
                browser_pane::PreviewKindTag::Local => "local",
                browser_pane::PreviewKindTag::Remote => "remote",
                browser_pane::PreviewKindTag::Artifact => "artifact",
            }))
        })?;
        Ok(opt_str_val(ctx, kind))
    });
    method(ctx, obj, "Refusal", move |ctx, _| {
        let code = read_tab(ctx, id, "BrowserTab.Refusal", |app, id| {
            // The engine and the address check know no workspace roots (files open as previews),
            // so translate refusal codes to match what this session's folder actually allows.
            Ok(app.workspace_panes.browser.host.tab(id).and_then(|t| t.refusal.clone()).map(|code| {
                let sid = app.browser_tab_session(id);
                let offers = app.browser_offers_workspace(sid);
                if code == "browser.address.web" && offers {
                    "browser.address.workspace".to_owned()
                } else if code == "browser.address.workspace" && !offers {
                    app.broad_workspace_refusal(sid)
                        .map_or("browser.address.web", browser_pane::policy::Refusal::code)
                        .to_owned()
                } else {
                    code
                }
            }))
        })?;
        Ok(opt_str_val(ctx, code.as_deref()))
    });
    method(ctx, obj, "Rejected", move |ctx, _| {
        let n = read_tab(ctx, id, "BrowserTab.Rejected", |app, id| {
            Ok(app.workspace_panes.browser.host.tab(id).map_or(0i64, |t| t.rejected as i64))
        })?;
        Ok(Val::from(n))
    });
    method(ctx, obj, "Files", move |ctx, _| {
        let files = read_tab(ctx, id, "BrowserTab.Files", |app, id| {
            Ok(app
                .workspace_panes
                .browser
                .host
                .tab(id)
                .map(|t| t.files.iter().map(|f| json_to_data(&chrome::file_json(f))).collect())
                .unwrap_or_default())
        })?;
        Ok(data_to_val(ctx, &Data::List(files)))
    });
    method(ctx, obj, "Zoom", move |ctx, _| {
        let z = read_tab(ctx, id, "BrowserTab.Zoom", |app, id| {
            Ok(app.workspace_panes.browser.host.tab(id).map_or(1.0, |t| t.zoom))
        })?;
        Ok(Val::num(z))
    });
    viewport::methods(ctx, obj, id)?;
    chrome::tab_methods(ctx, obj, id, asyncs.clear_cache)?;

    method(ctx, obj, "Navigate", move |ctx, args| {
        let url = arg_str(ctx, args, 0)?;
        let cap = scope::TabScope::capture(ctx);
        later(ctx, id, "BrowserTab:Navigate", move |s, id, _| {
            cap.mark_tab_driven(s, id);
            let agent = cap.driver(s).is_some();
            let sid = s.browser_tab_session(id).map(str::to_owned);
            let resolved = browser_pane::resolve_address(&url);
            if !cap.is_builtin_browser
                && !matches!(
                    s.resolve_preview_target(sid.as_deref(), &resolved, true),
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
            later(ctx, id, "BrowserTab", move |s, id, _| {
                if name != "Stop" {
                    s.workspace_panes.browser.host.clear_refusal(id);
                }
                if name == "Reload" {
                    s.workspace_panes.browser.proxy_wake_tried.remove(&id);
                    if s.workspace_panes.browser.host.tab(id).is_some_and(|t| t.residency().is_hibernated()) {
                        s.wake_browser_tab(id, s.active_browser_tab_id() == Some(id));
                        return;
                    }
                    s.ensure_preview_binding(id);
                }
                let host = &mut s.workspace_panes.browser.host;
                match name {
                    "Back" => host.back(id),
                    "Forward" => host.forward(id),
                    "Reload" => host.reload(id),
                    _ => host.stop(id),
                }
            })?;
            Ok(Val::UNDEFINED)
        });
    }
    method(ctx, obj, "SetZoom", move |ctx, args| {
        let direction = arg_str(ctx, args, 0)?;
        let step = match direction.as_str() {
            "in" => 1,
            "out" => -1,
            "reset" => 0,
            other => {
                return Err(JsError::runtime(format!(
                    "BrowserTab.SetZoom: unknown direction {other:?}"
                )));
            }
        };
        later(ctx, id, "BrowserTab:SetZoom", move |s, id, _| {
            s.workspace_panes.browser.host.step_zoom(id, step)
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Inspect", move |ctx, args| {
        let enabled = arg_opt_bool(args, 0)?;
        later(ctx, id, "BrowserTab:Inspect", move |s, id, _| {
            let on = s.workspace_panes.browser.host.tab(id).is_some_and(|t| t.inspecting);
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
        let o: opencode_plugin_spec::BrowserShowOptions =
            arg_opt_decode(ctx, args, 0, "BrowserShowOptions")?;
        let scope = scope::TabScope::capture(ctx);
        later(ctx, id, "BrowserTab:Show", move |s, id, _| {
            let Some(sid) = scope.target_session(s, o.session_id.as_deref()) else { return };
            s.register_existing_browser_tab_for_session(&sid, id, o.background != Some(true));
            s.workspace_panes.browser.host.focus_tab(id);
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Close", move |ctx, _| {
        later(ctx, id, "BrowserTab:Close", |s, id, tx| {
            match s
                .browser_tab_session(id)
                .map(str::to_owned)
                .or_else(|| s.active_session_id().map(str::to_owned))
            {
                Some(sid) => s.close_browser_tab_for_session(&sid, id, tx),
                None => s.forget_browser_tab(id),
            }
        })?;
        Ok(Val::UNDEFINED)
    });

    let id_dt = id_str.clone();
    let fn_dt = asyncs.devtools;
    method(ctx, obj, "DevtoolsAsync", move |ctx, args| {
        let target = fn_dt.val(ctx);
        let id_v = ctx.new_str(&id_dt);
        call_fn_val(
            ctx,
            target,
            Val::UNDEFINED,
            &[id_v, args.get(0), args.get(1), args.get(2)],
        )
    });
    let id_sc = id_str.clone();
    let fn_sc = asyncs.site_cookies;
    method(ctx, obj, "SiteCookiesAsync", move |ctx, _| {
        let target = fn_sc.val(ctx);
        let id_v = ctx.new_str(&id_sc);
        call_fn_val(ctx, target, Val::UNDEFINED, &[id_v])
    });
    let id_cs = id_str.clone();
    let fn_cs = asyncs.clear_site;
    method(ctx, obj, "ClearSiteAsync", move |ctx, _| {
        let target = fn_cs.val(ctx);
        let id_v = ctx.new_str(&id_cs);
        call_fn_val(ctx, target, Val::UNDEFINED, &[id_v])
    });
    let id_rf = id_str;
    let fn_rf = asyncs.read_file;
    method(ctx, obj, "ReadFileAsync", move |ctx, args| {
        let target = fn_rf.val(ctx);
        let id_v = ctx.new_str(&id_rf);
        call_fn_val(ctx, target, Val::UNDEFINED, &[id_v, args.get(0)])
    });
    Ok(obj)
}
