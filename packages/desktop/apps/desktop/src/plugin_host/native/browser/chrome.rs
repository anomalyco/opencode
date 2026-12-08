//! Native JS bindings for browser chrome Phase 1c features (`Find`, `StopFinding`, `FindResult`,
//! `ReloadIgnoreCache`, `ClearCacheAsync`, `Favicon`) and conversation app-link review draining.

use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, JsVal, Val, arg_bool, arg_opt_bool, arg_str,
    arg_u64, call_fn_val, data_to_val, map, method, record,
};
use rune::Tx;
use rune::time::Instant;

use super::super::opt_str_val;
use super::{App, DEVTOOLS_TIMEOUT, later, not_running, read_tab, scope, with_app};

pub(super) fn service_methods(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    // App-scheme link reviews are rendered natively by the host (`surfaces/browser/prompts/app_link.rs`)
    // so review tokens never cross into JS; keep `TakeAppLinkReview` returning null for compatibility.
    method(ctx, obj, "TakeAppLinkReview", |_, _| Ok(Val::NULL));
    method(ctx, obj, "SetSiteDetailed", |ctx, args| {
        let detailed = arg_bool(args, 0)?;
        let sc = scope::TabScope::capture(ctx);
        if !sc.is_builtin_browser || sc.tool_sid.is_some() {
            return Ok(Val::UNDEFINED);
        }
        with_app("Browser.SetSiteDetailed", |app| {
            app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                s.workspace_panes.browser.site_detailed = detailed;
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });
    // Selects the address-bar inline-completion range (`panel.tsx:255`, backward so caret sits at `focus`).
    method(ctx, obj, "SetAddressSelection", |ctx, args| {
        let anchor = arg_u64(args, 0)? as usize;
        let focus = arg_u64(args, 1)? as usize;
        let sc = scope::TabScope::capture(ctx);
        if !sc.is_builtin_browser || sc.tool_sid.is_some() {
            return Ok(Val::UNDEFINED);
        }
        crate::plugin_host::editors::set_selection("browser", 0, anchor, focus);
        let plugin: std::rc::Rc<str> = std::rc::Rc::from("browser");
        crate::plugin_host::cx::ask(&plugin, crate::plugin_host::cx::Request::Redraw);
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "AddressSelection", |ctx, _| {
        let sc = scope::TabScope::capture(ctx);
        if !sc.is_builtin_browser || sc.tool_sid.is_some() {
            return Ok(Val::NULL);
        }
        let (start, end, len, composing, focused, pasted) =
            with_app("Browser.AddressSelection", |app| {
                let (start, end, len, composing, focused) =
                    crate::plugin_host::editors::selection_in(app, "browser", 0);
                let pasted = crate::plugin_host::editors::take_pasted("browser", 0);
                Ok((start, end, len, composing, focused, pasted))
            })?;
        Ok(record(ctx, 6, |o| {
            o.int("start", start as i64);
            o.int("end", end as i64);
            o.int("len", len as i64);
            o.bool("composing", composing);
            o.bool("focused", focused);
            o.bool("pasted", pasted);
        }))
    });
    Ok(())
}

/// A downloaded file as the plugin sees it: Desktop's `files.list` fields (no path).
pub(super) fn file_json(f: &browser_pane::DownloadFile) -> serde_json::Value {
    let state = match f.state {
        browser_pane::DownloadState::Pending => "pending",
        browser_pane::DownloadState::Completed => "completed",
        browser_pane::DownloadState::Failed => "failed",
    };
    serde_json::json!({ "id": f.id, "name": f.name, "mime": f.mime, "bytes": f.bytes, "state": state, "error": f.error })
}

/// Reads a completed download of the page, off the UI thread: its text when it's UTF-8, else
/// its bytes in base64, as Desktop's `files.get` hands a file over; at most 5 MiB, its limit.
pub(super) fn read_file(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    const MAX: u64 = 5 * 1024 * 1024;
    let id = arg_str(ctx, args, 0)?;
    let file_id = arg_str(ctx, args, 1)?;
    let scope = scope::TabScope::capture(ctx);
    with_app("BrowserTab.ReadFileAsync", |app| {
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            let Some(tab_id) = id
                .parse::<u64>()
                .ok()
                .filter(|&id| s.workspace_panes.browser.host.tab(id).is_some())
            else {
                return done.reject(format!("No browser tab with tabID {id}"));
            };
            if let Err(err) = scope.check_tab(s, tab_id, true) {
                return done.reject(err);
            }
            let tab = s.workspace_panes.browser.host.tab(tab_id);
            let Some(file) = tab.and_then(|t| t.files.iter().find(|f| f.id == file_id)).cloned() else {
                return done.reject(format!(
                    "No downloaded file {file_id} in browser tab {id}: list them with browser_files"
                ));
            };
            match file.state {
                browser_pane::DownloadState::Pending => {
                    return done.reject(format!(
                        "{} is still downloading: check browser_files again",
                        file.name
                    ));
                }
                browser_pane::DownloadState::Failed => {
                    return done.reject(format!(
                        "{} didn't download ({})",
                        file.name,
                        file.error.as_deref().unwrap_or("failed")
                    ));
                }
                browser_pane::DownloadState::Completed => {}
            }
            // Opened only where the engine keeps downloads, never at a path the engine merely named.
            let Some(path) = s.workspace_panes.browser.host.download_path(tab_id, &file) else {
                return done.reject(format!(
                    "Couldn't read {}: it isn't in the browser's downloads folder",
                    file.name
                ));
            };
            rune_psychoscript::spawn_blocking(move || {
                use base64::Engine as _;
                use std::io::Read as _;
                let mut bytes = Vec::new();
                let read = std::fs::File::open(&path)
                    .and_then(|f| f.take(MAX + 1).read_to_end(&mut bytes));
                if let Err(e) = read {
                    return done.reject(format!("Couldn't read {}: {e}", file.name));
                }
                if bytes.len() as u64 > MAX {
                    return done.reject(format!("{} is over the 5 MiB limit", file.name));
                }
                let size = Data::Integer(bytes.len() as i64);
                let body = match String::from_utf8(bytes) {
                    Ok(text) => ("text", Data::String(text)),
                    Err(e) => (
                        "base64",
                        Data::String(base64::engine::general_purpose::STANDARD.encode(e.into_bytes())),
                    ),
                };
                done.complete(map([
                    ("name", Data::String(file.name)),
                    ("mime", Data::String(file.mime)),
                    ("bytes", size),
                    body,
                ]));
            });
        }));
        Ok(())
    })
}

pub(super) fn tab_methods(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    id: u64,
    clear_cache_fn: JsVal,
) -> JsResult<()> {
    // The strip's amber `prompt.tab` dot: the page waits on the user while the pane doesn't show it
    // (official `asking`, `packages/gui-plugins/src/browser/model.ts:900-904` at `b9a60d9d`).
    method(ctx, obj, "Asking", move |ctx, _| {
        let v = read_tab(ctx, id, "BrowserTab.Asking", |app, id| Ok(app.browser_tab_asking(id)))?;
        Ok(Val::bool(v))
    });
    // The strip's blue `tab.activity` dot: an agent opened or drove this tab while hidden
    // (official `unseen`, `packages/gui-plugins/src/browser/machine.ts:690-715` at `b9a60d9d`).
    method(ctx, obj, "Unseen", move |ctx, _| {
        let v = read_tab(ctx, id, "BrowserTab.Unseen", |app, id| Ok(app.browser_tab_unseen(id)))?;
        Ok(Val::bool(v))
    });
    // True while a link-opened tab's first page has not named itself yet (`UP-118`, `pane-machine.ts`).
    method(ctx, obj, "Unnamed", move |ctx, _| {
        let v = read_tab(ctx, id, "BrowserTab.Unnamed", |app, id| Ok(app.browser_tab_unnamed(id)))?;
        Ok(Val::bool(v))
    });
    // Shift+Click on the toolbar Reload button triggers hard reload (`panel.tsx:973`).
    method(ctx, obj, "ReloadFromClick", move |ctx, _| {
        let sc = scope::TabScope::capture(ctx);
        if !sc.is_builtin_browser || sc.tool_sid.is_some() {
            return Ok(Val::UNDEFINED);
        }
        let shift = with_app("BrowserTab.ReloadFromClick", |app| {
            Ok(app.workspace_panes.browser.shift_held)
        })?;
        later(ctx, id, "BrowserTab:ReloadFromClick", move |s, id, tx| {
            s.workspace_panes.browser.host.clear_refusal(id);
            s.workspace_panes.browser.proxy_wake_tried.remove(&id);
            if s.workspace_panes.browser.host.tab(id).is_some_and(|t| t.residency().is_hibernated()) {
                s.wake_browser_tab(id, s.active_browser_tab_id() == Some(id));
                return;
            }
            s.ensure_preview_binding(id);
            if shift || tx.mods().shift {
                s.workspace_panes.browser.host.reload_ignore_cache(id);
            } else {
                s.workspace_panes.browser.host.reload(id);
            }
        })?;
        Ok(Val::UNDEFINED)
    });
    // Opens the floating "Add page to session" note editor (`panel.tsx:1615-1665`).
    method(ctx, obj, "OpenNote", move |ctx, _| {
        let sc = scope::TabScope::capture(ctx);
        if !sc.is_builtin_browser || sc.tool_sid.is_some() {
            return Ok(Val::UNDEFINED);
        }
        later(ctx, id, "BrowserTab:OpenNote", move |s, id, _| {
            s.open_browser_page_note(id);
        })?;
        Ok(Val::UNDEFINED)
    });
    // True while element picker or element-comment spotlight is active (`panel.tsx:1244`).
    method(ctx, obj, "OverlayAccent", move |ctx, _| {
        let v = read_tab(ctx, id, "BrowserTab.OverlayAccent", |app, id| {
            Ok(app.browser_overlay_accent(id))
        })?;
        Ok(Val::bool(v))
    });
    method(ctx, obj, "IsPrivate", move |ctx, _| {
        let v = read_tab(ctx, id, "BrowserTab.IsPrivate", |app, id| {
            Ok(app
                .workspace_panes
                .browser
                .host
                .tab(id)
                .is_some_and(|t| t.context.is_isolated() || t.preview.is_some()))
        })?;
        Ok(Val::bool(v))
    });
    method(ctx, obj, "CanOpenExternally", move |ctx, _| {
        let v = read_tab(ctx, id, "BrowserTab.CanOpenExternally", |app, id| {
            Ok(app.browser_tab_external_url(id).is_some())
        })?;
        Ok(Val::bool(v))
    });
    method(ctx, obj, "OpenExternally", move |ctx, _| {
        let sc = scope::TabScope::capture(ctx);
        if !sc.is_builtin_browser || sc.tool_sid.is_some() {
            return Ok(Val::UNDEFINED);
        }
        later(ctx, id, "BrowserTab:OpenExternally", move |s, id, tx| {
            if s.live() {
                if s.browser_tab_external_url(id).is_some() {
                    s.open_browser_tab_externally(id, tx);
                } else {
                    crate::status_toast::fail(
                        s,
                        opencode_i18n::t!("rune.browser.menu.pageUnavailable").to_owned(),
                        String::new(),
                    );
                }
            }
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Favicon", move |ctx, _| {
        let v = read_tab(ctx, id, "BrowserTab.Favicon", |app, id| {
            Ok(app.workspace_panes.browser.host.tab(id).and_then(|t| t.favicon.clone()))
        })?;
        Ok(opt_str_val(ctx, v.as_deref()))
    });
    method(ctx, obj, "FindResult", move |ctx, _| {
        let sc = scope::TabScope::capture(ctx);
        if !sc.is_builtin_browser || sc.tool_sid.is_some() {
            return Ok(Val::NULL);
        }
        let found = read_tab(ctx, id, "BrowserTab.FindResult", |app, id| {
            Ok(app
                .workspace_panes
                .browser
                .host
                .tab(id)
                .and_then(|t| t.find.matches().map(|(a, total)| (t.find.query().to_owned(), a, total))))
        })?;
        Ok(match found {
            Some((query, active, total)) => data_to_val(
                ctx,
                &map([
                    ("query", Data::String(query)),
                    ("active", Data::Number(active as f64)),
                    ("total", Data::Number(total as f64)),
                ]),
            ),
            None => Val::NULL,
        })
    });
    method(ctx, obj, "Find", move |ctx, args| {
        let sc = scope::TabScope::capture(ctx);
        if !sc.is_builtin_browser || sc.tool_sid.is_some() {
            return Err(JsError::runtime(
                "BrowserTab.Find is restricted to the built-in browser find bar.",
            ));
        }
        let query = arg_str(ctx, args, 0)?;
        let forward = arg_opt_bool(args, 1)?.unwrap_or(true);
        let find_next = arg_opt_bool(args, 2)?.unwrap_or(false);
        later(ctx, id, "BrowserTab:Find", move |s, id, _| {
            if let Some(res) = s.workspace_panes.browser.host.tab(id).map(|t| t.residency())
                && matches!(
                    res,
                    browser_pane::TabResidency::Hibernated { .. } | browser_pane::TabResidency::Waking
                )
            {
                if res.is_hibernated() {
                    s.wake_browser_tab(id, s.active_browser_tab_id() == Some(id));
                }
                return;
            }
            s.workspace_panes.browser.host.find(id, &query, forward, false, find_next, true);
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "StopFinding", move |ctx, args| {
        let sc = scope::TabScope::capture(ctx);
        if !sc.is_builtin_browser || sc.tool_sid.is_some() {
            return Err(JsError::runtime(
                "BrowserTab.StopFinding is restricted to the built-in browser find bar.",
            ));
        }
        let clear = arg_opt_bool(args, 0)?.unwrap_or(true);
        later(ctx, id, "BrowserTab:StopFinding", move |s, id, _| {
            s.workspace_panes.browser.host.stop_find(id, clear);
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Focus", move |ctx, _| {
        let sc = scope::TabScope::capture(ctx);
        if !sc.is_builtin_browser || sc.tool_sid.is_some() {
            return Ok(Val::UNDEFINED);
        }
        later(ctx, id, "BrowserTab:Focus", move |s, id, tx| {
            if s.active_browser_tab_id() == Some(id) {
                tx.focus("browser-surface", false);
                s.focus_browser_page(id);
                s.workspace_panes.browser.host.focus_tab(id);
            }
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "ReloadIgnoreCache", move |ctx, _| {
        later(ctx, id, "BrowserTab:ReloadIgnoreCache", move |s, id, _| {
            s.workspace_panes.browser.host.clear_refusal(id);
            s.workspace_panes.browser.proxy_wake_tried.remove(&id);
            if s.workspace_panes.browser.host.tab(id).is_some_and(|t| t.residency().is_hibernated()) {
                s.wake_browser_tab(id, s.active_browser_tab_id() == Some(id));
                return;
            }
            s.ensure_preview_binding(id);
            s.workspace_panes.browser.host.reload_ignore_cache(id);
        })?;
        Ok(Val::UNDEFINED)
    });
    let id_str = id.to_string();
    method(ctx, obj, "ClearCacheAsync", move |ctx, _| {
        let target = clear_cache_fn.val(ctx);
        let arg0 = ctx.new_str(&id_str);
        call_fn_val(ctx, target, Val::UNDEFINED, &[arg0])
    });
    Ok(())
}

pub(super) fn clear_cache(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let id = arg_str(ctx, args, 0)?;
    let scope = scope::TabScope::capture(ctx);
    with_app("BrowserTab.ClearCacheAsync", |app| {
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            let failed = |message: String| map([("error", Data::String(message))]);
            let Some(id) = id
                .parse::<u64>()
                .ok()
                .filter(|&id| s.workspace_panes.browser.host.tab(id).is_some())
            else {
                return done.complete(failed(format!("No browser tab with tabID {id}")));
            };
            if let Err(err) = scope.check_tab(s, id, true) {
                return done.complete(failed(err));
            }
            if let Some(res) = s.workspace_panes.browser.host.tab(id).map(|t| t.residency())
                && matches!(
                    res,
                    browser_pane::TabResidency::Hibernated { .. } | browser_pane::TabResidency::Waking
                )
            {
                if res.is_hibernated() && !s.wake_browser_tab(id, s.active_browser_tab_id() == Some(id)) {
                    return done.complete(failed("Browser tab could not be woken.".to_owned()));
                }
                return done.complete(failed("Tab is waking; retry once loaded.".to_owned()));
            }
            if !s.workspace_panes.browser.host.has_live_sidecar() {
                return done.complete(failed(not_running(&s.workspace_panes.browser.host.status())));
            }
            scope.mark_tab_driven(s, id);
            s.workspace_panes.browser.host.freeze_tab(id, false);
            match s.workspace_panes.browser.host.clear_site_cache(id) {
                Ok(request) => {
                    s.workspace_panes.browser.devtools.insert(
                        request,
                        crate::surfaces::browser::PendingDevtools {
                            done,
                            deadline: Instant::now() + DEVTOOLS_TIMEOUT,
                            tab_id: id,
                            is_dialog: false,
                        },
                    );
                }
                Err(err) => done.complete(failed(err)),
            }
        }));
        Ok(())
    })
}
