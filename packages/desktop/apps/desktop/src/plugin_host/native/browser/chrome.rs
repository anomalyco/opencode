//! Native JS bindings for browser chrome Phase 1c features (`Find`, `StopFinding`, `FindResult`,
//! `ReloadIgnoreCache`, `ClearCacheAsync`, `Favicon`) and conversation app-link review draining.

use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_bool, arg_decode,
    arg_opt_bool, arg_str, arg_u64, data_to_val, map, method, record,
};
use rune::Tx;

use super::super::opt_str_val;
use super::tab::{reload_tab, tab_getter, tab_of};
use super::{App, app_later, devtools, is_builtin_chrome, later, read_tab, scope, with_app};

fn chrome_tab_later(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    id: u64,
    name: &'static str,
    what: &'static str,
    f: fn(&mut App, u64, &mut Tx),
) {
    method(ctx, obj, name, move |ctx, _| {
        if is_builtin_chrome(ctx) {
            later(ctx, id, what, f)?;
        }
        Ok(Val::UNDEFINED)
    });
}

pub(super) fn service_methods(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    // App-scheme link reviews are rendered natively by the host (`surfaces/browser/prompts/app_link.rs`)
    // so review tokens never cross into JS; keep `TakeAppLinkReview` returning null for compatibility.
    method(ctx, obj, "TakeAppLinkReview", |_, _| Ok(Val::NULL));
    method(ctx, obj, "SetSiteDetailed", |ctx, args| {
        let detailed = arg_bool(args, 0)?;
        if is_builtin_chrome(ctx) {
            app_later("Browser.SetSiteDetailed", move |s, _| {
                s.workspace_panes.browser.site_detailed = detailed;
            })?;
        }
        Ok(Val::UNDEFINED)
    });
    // Selects the address-bar inline-completion range (`panel.tsx:255`, backward so caret sits at `focus`).
    method(ctx, obj, "SetAddressSelection", |ctx, args| {
        let anchor = arg_u64(args, 0)? as usize;
        let focus = arg_u64(args, 1)? as usize;
        if is_builtin_chrome(ctx) {
            crate::plugin_host::editors::set_selection("browser", 0, anchor, focus);
            let plugin: std::rc::Rc<str> = std::rc::Rc::from("browser");
            crate::plugin_host::cx::ask(&plugin, crate::plugin_host::cx::Request::Redraw);
        }
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "AddressSelection", |ctx, _| {
        if !is_builtin_chrome(ctx) {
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
    let raw_open_or_reuse = opencode_plugin_runtime::js::tracked_async_fn(
        ctx,
        "Browser.OpenOrReuseAgentTabAsync",
        open_or_reuse_agent_tab,
    )?;
    let wrapped = opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=Browser.OpenOrReuseAgentTabAsync",
        OPEN_OR_REUSE_WRAPPER,
        &[raw_open_or_reuse, obj],
    )?;
    let k_open_or_reuse = ctx.key("OpenOrReuseAgentTabAsync");
    ctx.obj_set(obj, k_open_or_reuse, wrapped);
    Ok(())
}

const OPEN_OR_REUSE_WRAPPER: &str = r#"
return (function(raw, svc) {
  return function(spec) {
    return raw(spec).then(function(res) {
      if (res == null || res.id == null) return null;
      var tab = svc.Get(res.id);
      if (tab == null) return null;
      return {
        tab: tab,
        reused: Boolean(res.reused),
        beforeUrl: res.beforeUrl || "",
        beforeRejected: res.beforeRejected || 0
      };
    });
  };
});
"#;

/// Atomically reuses an eligible idle, unclaimed, agent-opened tab or opens a new tab in one
/// UI-thread turn, eliminating any TOCTOU window between reuse lookup and navigation.
fn open_or_reuse_agent_tab(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    done: Completer,
) -> JsResult<()> {
    let spec: opencode_plugin_spec::BrowserOpenSpec = arg_decode(ctx, args, 0, "BrowserOpenSpec")?;
    let scope = scope::TabScope::capture(ctx);
    app_later("Browser.OpenOrReuseAgentTabAsync", move |s, tx| {
        if !scope.is_builtin_browser || scope.tool_sid.is_none() || s.browser_unsupported() {
            return done.complete(Data::Nil);
        }
        if let Err(err) = scope.check_local_mcp_allowed(s) {
            return done.reject(err);
        }
        let Some(sid) = scope.target_session(s, spec.session_id.as_deref()) else {
            return done.complete(Data::Nil);
        };
        let url = if spec.url.trim().is_empty() { "about:blank" } else { spec.url.as_str() };
        let steal_focus = spec.background != Some(true);
        let target_pane = match spec.pane.as_deref() {
            Some("side") => Some(crate::panels::SessionPane::Side),
            Some("split") => Some(crate::panels::SessionPane::Split),
            Some("bottom") => Some(crate::panels::SessionPane::Bottom),
            _ => None,
        };
        if let Some(reused_id) = crate::surfaces::browser::rpc::find_reusable_agent_tab(s, &sid, url)
            .filter(|&id| scope.check_tab(s, id, true).is_ok())
        {
            let (before_url, before_rejected, is_preview) = tab_of(s, reused_id)
                .map(|t| (t.url.clone(), t.rejected, t.preview.is_some()))
                .unwrap_or_default();
            scope.mark_tab_driven(s, reused_id);
            let before_takeovers = crate::surfaces::browser::rpc::tab_user_takeovers(s, reused_id);
            s.show_pane_tab(tx, |s| {
                s.register_existing_browser_tab_for_session(&sid, reused_id, steal_focus);
                s.workspace_panes.browser.host.focus_tab(reused_id);
            });
            if is_preview || before_url != url {
                s.navigate_browser_tab_with_agent(reused_id, url, true);
            } else {
                reload_tab(s, reused_id, false, true);
            }
            crate::surfaces::browser::rpc::note_agent_nav(s, reused_id, before_takeovers);
            return done.complete(map([
                ("id", Data::String(reused_id.to_string())),
                ("reused", Data::Bool(true)),
                ("beforeUrl", Data::String(before_url)),
                ("beforeRejected", Data::Integer(before_rejected as i64)),
            ]));
        }
        let driver = scope.driver(s).unwrap_or(browser_pane::TabDriver::Agent);
        let id = s.show_pane_tab(tx, |s| {
            let id = s.open_new_controlled_browser_tab_for_session(
                Some(&sid),
                url,
                target_pane,
                steal_focus,
                driver,
            );
            crate::surfaces::browser::rpc::note_agent_opened_tab(s, id);
            id
        });
        done.complete(map([
            ("id", Data::String(id.to_string())),
            ("reused", Data::Bool(false)),
            ("beforeUrl", Data::String(String::new())),
            ("beforeRejected", Data::Integer(0)),
        ]));
    })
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
    app_later("BrowserTab.ReadFileAsync", move |s, _| {
        let Some(tab_id) = id.parse::<u64>().ok().filter(|&id| tab_of(s, id).is_some()) else {
            return done.reject(format!("No browser tab with tabID {id}"));
        };
        if let Err(err) = scope.check_tab(s, tab_id, true) {
            return done.reject(err);
        }
        let Some(file) = tab_of(s, tab_id).and_then(|t| t.files.iter().find(|f| f.id == file_id)).cloned() else {
            return done.reject(format!(
                "No downloaded file {file_id} in browser tab {id}: list them with browser_files"
            ));
        };
        match file.state {
            browser_pane::DownloadState::Pending => {
                return done.reject(format!("{} is still downloading: check browser_files again", file.name));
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
            // `Take<File>` gets no size hint from `read_to_end`: reserve the file's length (capped
            // at the limit) up front so the read doesn't regrow the buffer as it doubles.
            let read = std::fs::File::open(&path).and_then(|f| {
                let len = f.metadata().map_or(0, |m| m.len().min(MAX + 1));
                bytes.reserve_exact(usize::try_from(len).unwrap_or(0));
                f.take(MAX + 1).read_to_end(&mut bytes)
            });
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
    })
}

fn audio_mark(app: &App, id: u64) -> &'static str {
    match tab_of(app, id).map(|t| t.audio.mark()) {
        Some(browser_pane::audio::AudioMark::Playing) => "playing",
        Some(browser_pane::audio::AudioMark::Muted) => "muted",
        Some(browser_pane::audio::AudioMark::None) | None => "none",
    }
}

pub(super) fn tab_methods(ctx: &mut HostCtx<'_>, obj: Val, id: u64) -> JsResult<()> {
    // Strip dots (`Asking`, `Unseen`, `Unnamed`), overlay spotlight (`OverlayAccent`), privacy,
    // and external-open capability (`packages/gui-plugins/src/browser/{model,machine,panel}.ts*`).
    let bool_getters: [(&'static str, &'static str, fn(&App, u64) -> bool); 7] = [
        ("Heard", "BrowserTab.Heard", |a, id| a.workspace_panes.browser.host.tab_heard(id)),
        ("Asking", "BrowserTab.Asking", App::browser_tab_asking),
        ("Unseen", "BrowserTab.Unseen", App::browser_tab_unseen),
        ("Unnamed", "BrowserTab.Unnamed", App::browser_tab_unnamed),
        ("OverlayAccent", "BrowserTab.OverlayAccent", App::browser_overlay_accent),
        ("IsPrivate", "BrowserTab.IsPrivate", |a, id| tab_of(a, id).is_some_and(|t| t.context.is_isolated() || t.preview.is_some())),
        ("CanOpenExternally", "BrowserTab.CanOpenExternally", |a, id| a.browser_tab_external_url(id).is_some()),
    ];
    for (name, what, f) in bool_getters {
        tab_getter(ctx, obj, id, name, what, f, |_, v| Val::bool(v));
    }
    tab_getter(ctx, obj, id, "Favicon", "BrowserTab.Favicon", |a, id| tab_of(a, id).and_then(|t| t.favicon.clone()), |c, v| opt_str_val(c, v.as_deref()));
    // The tab's speaker: `none`, `playing` or `muted` (a page that made sound and is muted).
    tab_getter(ctx, obj, id, "Audio", "BrowserTab.Audio", audio_mark, |c, v| opt_str_val(c, Some(v)));
    chrome_tab_later(ctx, obj, id, "Mute", "BrowserTab:Mute", |s, id, _| s.workspace_panes.browser.host.set_tab_muted(id, true));
    chrome_tab_later(ctx, obj, id, "Unmute", "BrowserTab:Unmute", |s, id, _| s.workspace_panes.browser.host.set_tab_muted(id, false));
    chrome_tab_later(ctx, obj, id, "Reveal", "BrowserTab:Reveal", |s, id, tx| s.reveal_browser_tab(id, tx));

    // Shift+Click on the toolbar Reload button triggers hard reload (`panel.tsx:973`).
    method(ctx, obj, "ReloadFromClick", move |ctx, _| {
        if is_builtin_chrome(ctx) {
            let shift = with_app("BrowserTab.ReloadFromClick", |app| Ok(app.workspace_panes.browser.shift_held))?;
            let agent_driven = !devtools::is_builtin_user(ctx);
            later(ctx, id, "BrowserTab:ReloadFromClick", move |s, id, tx| {
                reload_tab(s, id, shift || tx.mods().shift, agent_driven);
            })?;
        }
        Ok(Val::UNDEFINED)
    });
    // Opens the floating "Add page to session" note editor (`panel.tsx:1615-1665`).
    chrome_tab_later(ctx, obj, id, "OpenNote", "BrowserTab:OpenNote", |s, id, _| s.open_browser_page_note(id));
    chrome_tab_later(ctx, obj, id, "OpenExternally", "BrowserTab:OpenExternally", |s, id, tx| {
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
    });
    chrome_tab_later(ctx, obj, id, "Focus", "BrowserTab:Focus", |s, id, tx| {
        if s.active_browser_tab_id() == Some(id) {
            tx.focus("browser-surface", false);
            s.focus_browser_page(id);
            s.workspace_panes.browser.host.focus_tab(id);
        }
    });
    method(ctx, obj, "FindResult", move |ctx, _| {
        if !is_builtin_chrome(ctx) {
            return Ok(Val::NULL);
        }
        let found = read_tab(ctx, id, "BrowserTab.FindResult", |app, id| {
            Ok(tab_of(app, id).and_then(|t| t.find.matches().map(|(a, total)| (t.find.query().to_owned(), a, total))))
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
        if !is_builtin_chrome(ctx) {
            return Err(JsError::runtime("BrowserTab.Find is restricted to the built-in browser find bar."));
        }
        let query = arg_str(ctx, args, 0)?;
        let forward = arg_opt_bool(args, 1)?.unwrap_or(true);
        let find_next = arg_opt_bool(args, 2)?.unwrap_or(false);
        later(ctx, id, "BrowserTab:Find", move |s, id, _| {
            if let Some(res) = tab_of(s, id).map(|t| t.residency())
                && matches!(res, browser_pane::TabResidency::Hibernated { .. } | browser_pane::TabResidency::Waking)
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
        if !is_builtin_chrome(ctx) {
            return Err(JsError::runtime("BrowserTab.StopFinding is restricted to the built-in browser find bar."));
        }
        let clear = arg_opt_bool(args, 0)?.unwrap_or(true);
        later(ctx, id, "BrowserTab:StopFinding", move |s, id, _| {
            s.workspace_panes.browser.host.stop_find(id, clear);
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "ReloadIgnoreCache", move |ctx, _| {
        let agent_driven = !devtools::is_builtin_user(ctx);
        later(ctx, id, "BrowserTab:ReloadIgnoreCache", move |s, id, _| {
            reload_tab(s, id, true, agent_driven);
        })?;
        Ok(Val::UNDEFINED)
    });
    Ok(())
}

pub(super) fn clear_cache(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let id = arg_str(ctx, args, 0)?;
    devtools::run_devtools_tab_op(ctx, "BrowserTab.ClearCacheAsync", id, done, false, |s, id, scope| {
        scope.mark_tab_driven(s, id);
        s.workspace_panes.browser.host.freeze_tab(id, false);
        s.workspace_panes.browser.host.clear_site_cache(id)
    })
}
