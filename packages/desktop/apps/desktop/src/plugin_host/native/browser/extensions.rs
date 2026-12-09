//! Native JS bindings for MV3 browser extension management in `Settings › Browser › Extensions`.
//!
//! Security boundary (`notes/review-rd274.md` & `notes/review-rd280.md`):
//! - EVERY sync and async method is strictly restricted to user actions in the bundled built-in
//!   `browser` plugin (`scope.is_builtin_browser && scope.tool_sid.is_none() && scope.in_flight.is_empty()`).
//!   Coding-agent MCP tools and third-party plugins are unconditionally refused.
//! - Folder installs open a native OS directory picker via `Tx::open_folder`; JS never passes
//!   arbitrary filesystem paths.
//! - User-facing errors return stable catalog reason codes (`"manifest" | "download" | "load" |
//!   "collision" | "expired" | "downgrade"`), never raw Rust strings.

use std::sync::{Arc, Mutex, PoisonError};

use browser_extensions::manager::{ExtensionManager, StagedInstall};
use browser_extensions::review::{InstallEffect, InstallEvent};
use browser_extensions::sources::{list_browser_extensions, list_chromium_sources};
use browser_extensions::{ExtensionSource, InstallFailure, ProfileExtension, StoredExtension};
use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Val, arg_bool, arg_opt_bool, arg_opt_str,
    arg_str, arg_val, async_method, data_to_val, json_to_data, json_to_val, map, method,
    val_to_data,
};
use rune::{FileDialogOptions, Tx};

use super::{App, Dep, cx, scope, with_app};
use crate::surfaces::browser::extensions::{
    BROWSER_EXTENSIONS, CHROME_STORE_VERSION, ExtInstallCore, cached_ext_list, failure_code_str,
    invalidate_cache, manager, platform_dirs, run_cleanup_effects, schedule_startup_sync,
};

const RESTRICTED: &str =
    "Browser extension management is restricted to user actions in Settings > Browser.";

fn require_builtin_user(ctx: &HostCtx<'_>) -> JsResult<()> {
    let sc = scope::TabScope::capture(ctx);
    if sc.is_builtin_browser && sc.tool_sid.is_none() && sc.in_flight.is_empty() {
        return Ok(());
    }
    Err(JsError::runtime(RESTRICTED))
}

fn decode_stored(ctx: &HostCtx<'_>, val: Val) -> Vec<StoredExtension> {
    let Ok(data) = val_to_data(ctx, val) else {
        return Vec::new();
    };
    let json = data.to_json();
    let Some(arr) = json.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| serde_json::from_value::<StoredExtension>(item.clone()).ok())
        .collect()
}

fn to_js_json(ctx: &mut HostCtx<'_>, val: &impl serde::Serialize) -> Val {
    let json = serde_json::to_value(val).unwrap_or(serde_json::Value::Null);
    json_to_val(ctx, &json)
}

fn failed_data(reason: InstallFailure) -> Data {
    map([
        ("type", Data::String("failed".into())),
        ("reason", Data::String(failure_code_str(reason).into())),
    ])
}

fn finish_stage_result(
    core: &Arc<Mutex<ExtInstallCore>>,
    mgr: &ExtensionManager,
    generation: u64,
    result: Result<StagedInstall, (InstallFailure, Option<String>)>,
) -> Data {
    match result {
        Ok(staged) => {
            let review_json = serde_json::to_value(&staged.review).unwrap_or(serde_json::Value::Null);
            let effects = {
                let mut guard = core.lock().unwrap_or_else(PoisonError::into_inner);
                let effs = guard.step(InstallEvent::Staged {
                    generation,
                    token: staged.token.clone(),
                    staged_dir: staged.staged_dir.clone(),
                    record: Box::new(staged.record.clone()),
                    review: Box::new(staged.review.clone()),
                });
                if effs.is_empty() {
                    guard.staged = Some(staged);
                } else {
                    // Generation was superseded before staging completed: clean up the stale dir.
                    mgr.remove_staging_dir(&staged.staged_dir);
                }
                effs
            };
            run_cleanup_effects(mgr, &effects);
            if !effects.is_empty() {
                return map([("type", Data::String("cancelled".into()))]);
            }
            map([
                ("type", Data::String("review".into())),
                ("review", json_to_data(&review_json)),
            ])
        }
        Err((reason, message)) => {
            let effects = {
                let mut guard = core.lock().unwrap_or_else(PoisonError::into_inner);
                guard.step(InstallEvent::StageFailed { generation, reason, message })
            };
            run_cleanup_effects(mgr, &effects);
            failed_data(reason)
        }
    }
}

pub(super) fn service_methods(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    method(ctx, obj, "ExtAvailable", |ctx, _| {
        cx::read(Dep::Browser);
        if require_builtin_user(ctx).is_err() {
            return Ok(Val::bool(false));
        }
        let avail = with_app("Browser.ExtAvailable", |app| {
            Ok(!app.browser_unsupported() && manager().is_ok())
        })?;
        Ok(Val::bool(avail))
    });

    method(ctx, obj, "ExtList", |ctx, args| {
        require_builtin_user(ctx)?;
        cx::read(Dep::Browser);
        let stored = decode_stored(ctx, arg_val(args, 0));
        let list: Vec<ProfileExtension> = with_app("Browser.ExtList", |app| {
            Ok(cached_ext_list(app, &stored))
        })?;
        Ok(to_js_json(ctx, &list))
    });

    method(ctx, obj, "ExtBrowserSources", |ctx, _| {
        require_builtin_user(ctx)?;
        let sources = list_chromium_sources(&platform_dirs());
        Ok(to_js_json(ctx, &sources))
    });

    method(ctx, obj, "ExtBrowserList", |ctx, args| {
        require_builtin_user(ctx)?;
        let browser_id = arg_str(ctx, args, 0)?;
        let profile_id = arg_str(ctx, args, 1)?;
        let stored = decode_stored(ctx, arg_val(args, 2));
        let changed = with_app("Browser.ExtBrowserList", |app| {
            Ok(app.kernel.slots.get(&BROWSER_EXTENSIONS).integrity_failed.clone())
        })?;
        let list = list_browser_extensions(&platform_dirs(), &browser_id, &profile_id, &stored, &changed);
        Ok(to_js_json(ctx, &list))
    });

    method(ctx, obj, "ExtCancelReview", |ctx, _| {
        require_builtin_user(ctx)?;
        with_app("Browser.ExtCancelReview", |app| {
            let core = app.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
            let effects = {
                let mut guard = core.lock().unwrap_or_else(PoisonError::into_inner);
                let effs = guard.step(InstallEvent::Cancel);
                if let Some(old) = guard.staged.take()
                    && let Ok(mgr) = manager()
                {
                    mgr.remove_staging_dir(&old.staged_dir);
                }
                effs
            };
            if let Ok(mgr) = manager() {
                run_cleanup_effects(&mgr, &effects);
            }
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });

    method(ctx, obj, "ExtSetEnabled", |ctx, args| {
        require_builtin_user(ctx)?;
        let ext_id = arg_str(ctx, args, 0)?;
        let enabled = arg_bool(args, 1)?;
        let mut stored = decode_stored(ctx, arg_val(args, 2));
        let mut found = false;
        for rec in &mut stored {
            if rec.id == ext_id {
                rec.enabled = enabled;
                found = true;
                break;
            }
        }
        if !found {
            return Ok(data_to_val(ctx, &map([("ok", Data::Bool(false))])));
        }
        let records_json =
            serde_json::to_value(&stored).unwrap_or(serde_json::Value::Array(Vec::new()));
        with_app("Browser.ExtSetEnabled", |app| {
            app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                if !enabled {
                    s.workspace_panes.browser.host.disable_extension_live(&ext_id);
                }
                let mut need_restart = false;
                if enabled
                    && s.workspace_panes.browser.host.has_live_sidecar()
                    && s.workspace_panes.browser.host.engine_extensions()
                    && !s.workspace_panes.browser.host.reenable_extension_live(&ext_id)
                {
                    need_restart = true;
                }
                schedule_startup_sync(s, stored, true, need_restart);
            }));
            Ok(())
        })?;
        Ok(data_to_val(
            ctx,
            &map([("ok", Data::Bool(true)), ("records", json_to_data(&records_json))]),
        ))
    });

    method(ctx, obj, "ExtRemove", |ctx, args| {
        require_builtin_user(ctx)?;
        let ext_id = arg_str(ctx, args, 0)?;
        let mut stored = decode_stored(ctx, arg_val(args, 1));
        let removed = stored
            .iter()
            .position(|r| r.id == ext_id)
            .map(|pos| stored.remove(pos));
        let Some(rec) = removed else {
            return Ok(data_to_val(ctx, &map([("ok", Data::Bool(false))])));
        };
        let records_json =
            serde_json::to_value(&stored).unwrap_or(serde_json::Value::Array(Vec::new()));
        with_app("Browser.ExtRemove", |app| {
            app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                s.workspace_panes.browser.host.disable_extension_live(&ext_id);
                let core = s.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
                let effects = core
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .step(InstallEvent::ExtensionRemoved { id: ext_id.clone() });
                s.kernel
                    .slots
                    .get_mut(&BROWSER_EXTENSIONS)
                    .integrity_failed
                    .remove(&ext_id);
                invalidate_cache(s);
                if let Ok(mgr) = manager() {
                    rune_psychoscript::spawn_blocking(move || {
                        run_cleanup_effects(&mgr, &effects);
                        mgr.remove_managed_dir(&rec);
                    });
                }
                schedule_startup_sync(s, stored, true, false);
            }));
            Ok(())
        })?;
        Ok(data_to_val(
            ctx,
            &map([("ok", Data::Bool(true)), ("records", json_to_data(&records_json))]),
        ))
    });

    method(ctx, obj, "ExtSync", |ctx, args| {
        require_builtin_user(ctx)?;
        let stored = decode_stored(ctx, arg_val(args, 0));
        let restart_if_live = arg_opt_bool(args, 1)?;
        with_app("Browser.ExtSync", |app| {
            app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                schedule_startup_sync(s, stored, true, restart_if_live == Some(true));
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });

    method(ctx, obj, "ExtActions", |ctx, args| {
        require_builtin_user(ctx)?;
        cx::read(Dep::Browser);
        let stored = decode_stored(ctx, arg_val(args, 0));
        let items: Vec<serde_json::Value> = with_app("Browser.ExtActions", |app| {
            let profiles = cached_ext_list(app, &stored);
            let live = app.workspace_panes.browser.host.extension_actions().to_vec();
            let mut out = Vec::new();
            for rec in stored.iter().filter(|r| r.enabled) {
                let Some(desc) = profiles.iter().find(|p| p.id == rec.id) else { continue };
                let act = live.iter().find(|a| a.ext_id == rec.id);
                let title = act
                    .map(|a| a.title.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&desc.name);
                let icon = act
                    .and_then(|a| a.icon.as_deref())
                    .filter(|s| !s.is_empty())
                    .or(desc.icon.as_deref());
                let badge = act.map(|a| a.badge_text.as_str()).filter(|s| !s.is_empty());
                let badge_bg = act.and_then(|a| a.badge_color.as_deref()).filter(|s| !s.is_empty());
                let badge_fg = act
                    .and_then(|a| a.badge_text_color.as_deref())
                    .filter(|s| !s.is_empty());
                let enabled = act.is_none_or(|a| a.enabled);
                let popup = act.and_then(|a| a.popup.as_deref()).or(desc.popup.as_deref());
                let options = act.and_then(|a| a.options.as_deref()).or(desc.options.as_deref());
                let actionable = act.is_some_and(|a| a.popup.is_some() || a.enabled)
                    || popup.is_some()
                    || options.is_some();
                out.push(serde_json::json!({
                    "id": rec.id,
                    "name": desc.name,
                    "title": title,
                    "icon": icon,
                    "badge": badge,
                    "badgeColor": badge_bg,
                    "badgeTextColor": badge_fg,
                    "enabled": enabled && actionable,
                    "popup": popup,
                    "options": options,
                }));
            }
            out.sort_by(|a, b| {
                a["name"]
                    .as_str()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .cmp(&b["name"].as_str().unwrap_or("").to_ascii_lowercase())
            });
            Ok(out)
        })?;
        Ok(to_js_json(ctx, &items))
    });

    method(ctx, obj, "ExtClick", |ctx, args| {
        require_builtin_user(ctx)?;
        let ext_id = arg_str(ctx, args, 0)?;
        let tab_id_str = arg_opt_str(ctx, args, 1)?;
        let options_url = arg_opt_str(ctx, args, 2)?;
        let tab_id = tab_id_str.as_deref().and_then(|s| s.parse::<u64>().ok());
        with_app("Browser.ExtClick", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                let host = &mut s.workspace_panes.browser.host;
                let has_action = host.extension_actions().iter().any(|a| a.ext_id == ext_id);
                if !has_action
                    && let Some(url) =
                        options_url.filter(|u| u.starts_with(&format!("chrome-extension://{ext_id}/")))
                {
                    let new_id = host.open_extension_page_tab(&url);
                    if let Some(sid) = s.active_session_id().map(str::to_owned) {
                        s.workspace_panes.browser.session_tabs.entry(sid).or_default().push(new_id);
                    }
                    s.workspace_panes.browser.host.focus_tab(new_id);
                    return;
                }
                let toggle_owner = if let Some(p) = host.extension_popup()
                    && p.ext_id == ext_id
                {
                    p.about_tab.or_else(|| host.focused_tab_id())
                } else {
                    None
                };
                let was_focused = host.popup_focused();
                host.click_extension(&ext_id, browser_pane::PopupPlacement::default(), tab_id);
                let closed = host.popup_tab_id().is_none();
                if closed
                    && !was_focused
                    && let Some(owner) = toggle_owner
                {
                    crate::surfaces::browser::extensions::restore_popup_owner_focus_if_pane_focused(
                        s,
                        owner,
                        tx.focused(),
                    );
                }
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });

    method(ctx, obj, "ExtClosePopup", |ctx, _| {
        require_builtin_user(ctx)?;
        with_app("Browser.ExtClosePopup", |app| {
            app.later(Box::new(|s: &mut App, tx: &mut Tx| {
                crate::surfaces::browser::extensions::dismiss_popup_preserving_focus(s, tx.focused());
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });

    async_method(ctx, obj, "ExtStageStoreAsync", stage_store)?;
    async_method(ctx, obj, "ExtStageBrowserAsync", stage_browser)?;
    async_method(ctx, obj, "ExtStageFolderAsync", stage_folder)?;
    async_method(ctx, obj, "ExtApproveAsync", approve_review)?;
    Ok(())
}

fn begin_stage(
    core: &Arc<Mutex<ExtInstallCore>>,
    mgr: &ExtensionManager,
    source: ExtensionSource,
) -> Option<u64> {
    let mut guard = core.lock().unwrap_or_else(PoisonError::into_inner);
    let generation = guard.next_generation();
    let effects = guard.step(InstallEvent::BeginStage { generation, source });
    if !matches!(
        guard.machine.state,
        browser_extensions::review::InstallState::Staging { generation: g, .. } if g == generation
    ) {
        return None;
    }
    if let Some(old) = guard.staged.take() {
        mgr.remove_staging_dir(&old.staged_dir);
    }
    run_cleanup_effects(mgr, &effects);
    Some(generation)
}

fn stage_store(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    require_builtin_user(ctx)?;
    let url = arg_str(ctx, args, 0)?;
    let stored = decode_stored(ctx, arg_val(args, 1));
    with_app("Browser.ExtStageStoreAsync", |app| {
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            let Ok(mgr) = manager() else {
                return done.complete(failed_data(InstallFailure::Load));
            };
            let core = s.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
            let Some(generation) = begin_stage(&core, &mgr, ExtensionSource::Store) else {
                return done.complete(failed_data(InstallFailure::Load));
            };
            rune_psychoscript::spawn_blocking(move || {
                let res = mgr.stage_store_install(&url, CHROME_STORE_VERSION, &stored);
                done.complete(finish_stage_result(&core, &mgr, generation, res));
            });
        }));
        Ok(())
    })
}

fn stage_browser(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    require_builtin_user(ctx)?;
    let browser_id = arg_str(ctx, args, 0)?;
    let profile_id = arg_str(ctx, args, 1)?;
    let ext_id = arg_str(ctx, args, 2)?;
    let stored = decode_stored(ctx, arg_val(args, 3));
    with_app("Browser.ExtStageBrowserAsync", |app| {
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            let Ok(mgr) = manager() else {
                return done.complete(failed_data(InstallFailure::Load));
            };
            let core = s.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
            let Some(generation) = begin_stage(&core, &mgr, ExtensionSource::Browser) else {
                return done.complete(failed_data(InstallFailure::Load));
            };
            let dirs = platform_dirs();
            rune_psychoscript::spawn_blocking(move || {
                let res = mgr.stage_browser_install(&dirs, &browser_id, &profile_id, &ext_id, &stored);
                done.complete(finish_stage_result(&core, &mgr, generation, res));
            });
        }));
        Ok(())
    })
}

fn stage_folder(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    require_builtin_user(ctx)?;
    let title = arg_str(ctx, args, 0)?;
    let stored = decode_stored(ctx, arg_val(args, 1));
    with_app("Browser.ExtStageFolderAsync", |app| {
        app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
            let opts = FileDialogOptions { title, ..Default::default() };
            let core = s.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
            tx.open_folder(opts, move |_app: &mut App, picked, _tx: &mut Tx| {
                let Ok(Some(folder)) = picked else {
                    return done.complete(map([("type", Data::String("cancelled".into()))]));
                };
                let Ok(mgr) = manager() else {
                    return done.complete(failed_data(InstallFailure::Load));
                };
                let Some(generation) = begin_stage(&core, &mgr, ExtensionSource::Folder) else {
                    return done.complete(failed_data(InstallFailure::Load));
                };
                rune_psychoscript::spawn_blocking(move || {
                    let res = mgr.stage_folder_install(&folder, &stored);
                    done.complete(finish_stage_result(&core, &mgr, generation, res));
                });
            });
        }));
        Ok(())
    })
}

fn approve_review(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    require_builtin_user(ctx)?;
    let token = arg_str(ctx, args, 0)?;
    let mut stored = decode_stored(ctx, arg_val(args, 1));
    with_app("Browser.ExtApproveAsync", |app| {
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            let Ok(mgr) = manager() else {
                return done.complete(failed_data(InstallFailure::Load));
            };
            let core = s.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
            let (effects, staged_opt) = {
                let mut guard = core.lock().unwrap_or_else(PoisonError::into_inner);
                let effs = guard.step(InstallEvent::Approve { token: token.clone() });
                let staged = if effs.iter().any(|e| matches!(e, InstallEffect::VerifyAndSwap { .. })) {
                    guard.staged.take()
                } else {
                    if let Some(old) = guard.staged.take() {
                        mgr.remove_staging_dir(&old.staged_dir);
                    }
                    None
                };
                (effs, staged)
            };
            run_cleanup_effects(&mgr, &effects);
            if let Some(reason) = effects.iter().find_map(|e| match e {
                InstallEffect::RejectApproval(r) => Some(*r),
                _ => None,
            }) {
                return done.complete(failed_data(reason));
            }
            let Some(staged) = staged_opt else {
                let mut guard = core.lock().unwrap_or_else(PoisonError::into_inner);
                let _ = guard.step(InstallEvent::SwapFailed {
                    reason: InstallFailure::Expired,
                    message: None,
                });
                return done.complete(failed_data(InstallFailure::Expired));
            };
            // Unload any running copy first so Windows file handles inside `<root>/<id>` do not block rename.
            s.workspace_panes.browser.host.disable_extension_live(&staged.record.id);
            s.kernel
                .slots
                .get_mut(&BROWSER_EXTENSIONS)
                .integrity_failed
                .remove(&staged.record.id);
            invalidate_cache(s);
            rune_psychoscript::spawn_blocking(move || match mgr.approve_staged(staged, &token) {
                Ok(swap) => {
                    if let Some(pos) = stored.iter().position(|r| r.id == swap.record.id) {
                        stored[pos] = swap.record.clone();
                    } else {
                        stored.push(swap.record.clone());
                    }
                    mgr.finalize_swap(&swap);
                    {
                        let mut guard = core.lock().unwrap_or_else(PoisonError::into_inner);
                        let _ = guard.step(InstallEvent::SwapSucceeded);
                    }
                    let ext_json =
                        serde_json::to_value(&swap.profile).unwrap_or(serde_json::Value::Null);
                    let recs_json =
                        serde_json::to_value(&stored).unwrap_or(serde_json::Value::Array(Vec::new()));
                    done.complete(map([
                        ("type", Data::String("installed".into())),
                        ("extension", json_to_data(&ext_json)),
                        ("records", json_to_data(&recs_json)),
                    ]));
                }
                Err(reason) => {
                    let effects = {
                        let mut guard = core.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.step(InstallEvent::SwapFailed { reason, message: None })
                    };
                    run_cleanup_effects(&mgr, &effects);
                    done.complete(failed_data(reason));
                }
            });
        }));
        Ok(())
    })
}
