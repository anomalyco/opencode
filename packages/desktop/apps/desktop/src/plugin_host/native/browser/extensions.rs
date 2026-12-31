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

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use browser_extensions::manager::{ExtensionManager, StagedInstall};
use browser_extensions::review::{InstallEffect, InstallEvent};
use browser_extensions::sources::{list_browser_extensions, list_chromium_sources};
use browser_extensions::{ExtensionSource, InstallFailure, ProfileExtension, StoredExtension};
use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Key, Val, arg_bool, arg_opt_bool,
    arg_opt_str, arg_str, arg_val, async_method, decode_data, json_into_data, json_to_val, map,
    method, record, val_to_data,
};
use rune::{FileDialogOptions, Tx};

use super::super::opt_str_val;
use super::{App, Dep, app_later, cx, is_builtin_user, with_app};
use crate::surfaces::browser::extensions::{
    BROWSER_EXTENSIONS, CHROME_STORE_VERSION, ExtInstallCore, cached_ext_list, failure_code_str,
    invalidate_cache, manager, platform_dirs, run_cleanup_effects, schedule_startup_sync,
};

fn cmp_ignore_ascii_case(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes().map(|c| c.to_ascii_lowercase()).cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

const RESTRICTED: &str =
    "Browser extension management is restricted to user actions in Settings > Browser.";

fn require_builtin_user(ctx: &HostCtx<'_>) -> JsResult<()> {
    if is_builtin_user(ctx) {
        return Ok(());
    }
    Err(JsError::runtime(RESTRICTED))
}

fn ext_method(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &'static str,
    f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>) -> JsResult<Val> + 'static,
) {
    method(ctx, obj, name, move |ctx, args| {
        require_builtin_user(ctx)?;
        f(ctx, args)
    });
}

fn ext_async(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &'static str,
    f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>, Completer) -> JsResult<()> + 'static,
) -> JsResult<()> {
    async_method(ctx, obj, name, move |ctx, args, done| {
        require_builtin_user(ctx)?;
        f(ctx, args, done)
    })
}

fn lock_core(core: &Arc<Mutex<ExtInstallCore>>) -> MutexGuard<'_, ExtInstallCore> {
    core.lock().unwrap_or_else(PoisonError::into_inner)
}

fn decode_stored(ctx: &HostCtx<'_>, val: Val) -> Vec<StoredExtension> {
    let Ok(Data::List(items)) = val_to_data(ctx, val) else {
        return Vec::new();
    };
    items.iter().filter_map(|item| decode_data::<StoredExtension>(item).ok()).collect()
}

fn to_js_json(ctx: &mut HostCtx<'_>, val: &impl serde::Serialize) -> Val {
    let json = serde_json::to_value(val).unwrap_or(serde_json::Value::Null);
    json_to_val(ctx, &json)
}

fn records_json(stored: &[StoredExtension]) -> serde_json::Value {
    serde_json::to_value(stored).unwrap_or_else(|_| serde_json::Value::Array(Vec::new()))
}

fn set_key_str(ctx: &mut HostCtx<'_>, obj: Val, key: Key, value: &str) {
    let val = ctx.new_str(value);
    ctx.obj_set(obj, key, val);
}

fn set_key_opt_str(ctx: &mut HostCtx<'_>, obj: Val, key: Key, value: Option<&str>) {
    let val = opt_str_val(ctx, value);
    ctx.obj_set(obj, key, val);
}

fn ok_records_val(ctx: &mut HostCtx<'_>, records: &serde_json::Value) -> Val {
    const KEY_OK: Key = Key::new("ok");
    const KEY_RECORDS: Key = Key::new("records");
    let obj = ctx.new_object(2);
    ctx.obj_set(obj, KEY_OK, Val::bool(true));
    let val = json_to_val(ctx, records);
    ctx.obj_set(obj, KEY_RECORDS, val);
    obj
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
                let mut guard = lock_core(core);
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
                ("review", json_into_data(review_json)),
            ])
        }
        Err((reason, message)) => {
            let effects = lock_core(core).step(InstallEvent::StageFailed { generation, reason, message });
            run_cleanup_effects(mgr, &effects);
            failed_data(reason)
        }
    }
}

fn spawn_stage(
    core: Arc<Mutex<ExtInstallCore>>,
    source: ExtensionSource,
    done: Completer,
    work: impl FnOnce(&ExtensionManager) -> Result<StagedInstall, (InstallFailure, Option<String>)>
    + Send
    + 'static,
) {
    let Ok(mgr) = manager() else {
        return done.complete(failed_data(InstallFailure::Load));
    };
    let Some(generation) = begin_stage(&core, &mgr, source) else {
        return done.complete(failed_data(InstallFailure::Load));
    };
    rune_psychoscript::spawn_blocking(move || {
        let res = work(&mgr);
        done.complete(finish_stage_result(&core, &mgr, generation, res));
    });
}

pub(super) fn service_methods(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    method(ctx, obj, "ExtAvailable", |ctx, _| {
        cx::read(Dep::Browser);
        if !is_builtin_user(ctx) {
            return Ok(Val::bool(false));
        }
        let avail = with_app("Browser.ExtAvailable", |app| {
            Ok(!app.browser_unsupported() && manager().is_ok())
        })?;
        Ok(Val::bool(avail))
    });

    ext_method(ctx, obj, "ExtList", |ctx, args| {
        cx::read(Dep::Browser);
        let stored = decode_stored(ctx, arg_val(args, 0));
        let list: Vec<ProfileExtension> = with_app("Browser.ExtList", |app| Ok(cached_ext_list(app, &stored)))?;
        Ok(to_js_json(ctx, &list))
    });

    ext_method(ctx, obj, "ExtBrowserSources", |ctx, _| {
        let sources = list_chromium_sources(&platform_dirs());
        Ok(to_js_json(ctx, &sources))
    });

    ext_method(ctx, obj, "ExtBrowserList", |ctx, args| {
        let browser_id = arg_str(ctx, args, 0)?;
        let profile_id = arg_str(ctx, args, 1)?;
        let stored = decode_stored(ctx, arg_val(args, 2));
        let changed = with_app("Browser.ExtBrowserList", |app| {
            Ok(app.kernel.slots.get(&BROWSER_EXTENSIONS).integrity_failed.clone())
        })?;
        let list = list_browser_extensions(&platform_dirs(), &browser_id, &profile_id, &stored, &changed);
        Ok(to_js_json(ctx, &list))
    });

    ext_method(ctx, obj, "ExtCancelReview", |_, _| {
        with_app("Browser.ExtCancelReview", |app| {
            let core = app.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
            let effects = {
                let mut guard = lock_core(&core);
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

    ext_method(ctx, obj, "ExtSetEnabled", |ctx, args| {
        let ext_id = arg_str(ctx, args, 0)?;
        let enabled = arg_bool(args, 1)?;
        let mut stored = decode_stored(ctx, arg_val(args, 2));
        let Some(rec) = stored.iter_mut().find(|r| r.id == ext_id) else {
            return Ok(record(ctx, 1, |r| {
                r.bool("ok", false);
            }));
        };
        rec.enabled = enabled;
        let records = records_json(&stored);
        app_later("Browser.ExtSetEnabled", move |s, _| {
            let host = &mut s.workspace_panes.browser.host;
            if !enabled {
                host.disable_extension_live(&ext_id);
            }
            let need_restart = enabled
                && host.has_live_sidecar()
                && host.engine_extensions()
                && !host.reenable_extension_live(&ext_id);
            schedule_startup_sync(s, stored, true, need_restart);
        })?;
        Ok(ok_records_val(ctx, &records))
    });

    ext_method(ctx, obj, "ExtRemove", |ctx, args| {
        let ext_id = arg_str(ctx, args, 0)?;
        let mut stored = decode_stored(ctx, arg_val(args, 1));
        let Some(rec) = stored.iter().position(|r| r.id == ext_id).map(|pos| stored.remove(pos)) else {
            return Ok(record(ctx, 1, |r| {
                r.bool("ok", false);
            }));
        };
        let records = records_json(&stored);
        app_later("Browser.ExtRemove", move |s, _| {
            s.workspace_panes.browser.host.disable_extension_live(&ext_id);
            let core = s.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
            let effects = lock_core(&core).step(InstallEvent::ExtensionRemoved { id: ext_id.clone() });
            s.kernel.slots.get_mut(&BROWSER_EXTENSIONS).integrity_failed.remove(&ext_id);
            invalidate_cache(s);
            if let Ok(mgr) = manager() {
                rune_psychoscript::spawn_blocking(move || {
                    run_cleanup_effects(&mgr, &effects);
                    mgr.remove_managed_dir(&rec);
                });
            }
            schedule_startup_sync(s, stored, true, false);
        })?;
        Ok(ok_records_val(ctx, &records))
    });

    ext_method(ctx, obj, "ExtSync", |ctx, args| {
        let stored = decode_stored(ctx, arg_val(args, 0));
        let restart_if_live = arg_opt_bool(args, 1)? == Some(true);
        app_later("Browser.ExtSync", move |s, _| {
            schedule_startup_sync(s, stored, true, restart_if_live);
        })?;
        Ok(Val::UNDEFINED)
    });

    ext_method(ctx, obj, "ExtActions", |ctx, args| {
        const KEY_ID: Key = Key::new("id");
        const KEY_NAME: Key = Key::new("name");
        const KEY_TITLE: Key = Key::new("title");
        const KEY_ICON: Key = Key::new("icon");
        const KEY_BADGE: Key = Key::new("badge");
        const KEY_BADGE_COLOR: Key = Key::new("badgeColor");
        const KEY_BADGE_TEXT_COLOR: Key = Key::new("badgeTextColor");
        const KEY_ENABLED: Key = Key::new("enabled");
        const KEY_POPUP: Key = Key::new("popup");
        const KEY_OPTIONS: Key = Key::new("options");
        cx::read(Dep::Browser);
        let stored = decode_stored(ctx, arg_val(args, 0));
        with_app("Browser.ExtActions", |app| {
            let profiles = cached_ext_list(app, &stored);
            let live = app.workspace_panes.browser.host.extension_actions();
            let mut rows = Vec::new();
            for rec in stored.iter().filter(|r| r.enabled) {
                let Some(desc) = profiles.iter().find(|p| p.id == rec.id) else { continue };
                let act = live.iter().find(|a| a.ext_id == rec.id);
                rows.push((rec, desc, act));
            }
            rows.sort_unstable_by(|a, b| {
                cmp_ignore_ascii_case(&a.1.name, &b.1.name).then_with(|| a.0.id.cmp(&b.0.id))
            });
            let out = ctx.new_array(rows.len());
            for (rec, desc, act) in rows {
                let title = act.map(|a| a.title.as_str()).filter(|s| !s.is_empty()).unwrap_or(&desc.name);
                let icon = act.and_then(|a| a.icon.as_deref()).filter(|s| !s.is_empty()).or(desc.icon.as_deref());
                let badge = act.map(|a| a.badge_text.as_str()).filter(|s| !s.is_empty());
                let badge_bg = act.and_then(|a| a.badge_color.as_deref()).filter(|s| !s.is_empty());
                let badge_fg = act.and_then(|a| a.badge_text_color.as_deref()).filter(|s| !s.is_empty());
                let enabled = act.is_none_or(|a| a.enabled);
                let popup = act.and_then(|a| a.popup.as_deref()).or(desc.popup.as_deref());
                let options = act.and_then(|a| a.options.as_deref()).or(desc.options.as_deref());
                let actionable = act.is_some_and(|a| a.popup.is_some() || a.enabled)
                    || popup.is_some()
                    || options.is_some();
                let item = ctx.new_object(10);
                set_key_str(ctx, item, KEY_ID, &rec.id);
                set_key_str(ctx, item, KEY_NAME, &desc.name);
                set_key_str(ctx, item, KEY_TITLE, title);
                set_key_opt_str(ctx, item, KEY_ICON, icon);
                set_key_opt_str(ctx, item, KEY_BADGE, badge);
                set_key_opt_str(ctx, item, KEY_BADGE_COLOR, badge_bg);
                set_key_opt_str(ctx, item, KEY_BADGE_TEXT_COLOR, badge_fg);
                ctx.obj_set(item, KEY_ENABLED, Val::bool(enabled && actionable));
                set_key_opt_str(ctx, item, KEY_POPUP, popup);
                set_key_opt_str(ctx, item, KEY_OPTIONS, options);
                ctx.array_push(out, item);
            }
            Ok(out)
        })
    });

    ext_method(ctx, obj, "ExtClick", |ctx, args| {
        let ext_id = arg_str(ctx, args, 0)?;
        let tab_id = arg_opt_str(ctx, args, 1)?.as_deref().and_then(|s| s.parse::<u64>().ok());
        let options_url = arg_opt_str(ctx, args, 2)?;
        app_later("Browser.ExtClick", move |s, tx| {
            let host = &mut s.workspace_panes.browser.host;
            let has_action = host.extension_actions().iter().any(|a| a.ext_id == ext_id);
            if !has_action
                && let Some(url) = options_url.filter(|u| {
                    u.strip_prefix("chrome-extension://")
                        .and_then(|r| r.strip_prefix(ext_id.as_str()))
                        .is_some_and(|r| r.starts_with('/'))
                })
            {
                let new_id = host.open_extension_page_tab(&url);
                let routed = match &*s.route {
                    crate::Route::Session { server, id } => Some((server.clone(), id.clone())),
                    _ => None,
                };
                if let Some(key) = routed {
                    s.workspace_panes.browser.session_tabs.entry(key).or_default().push(new_id);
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
            if host.popup_tab_id().is_none()
                && !was_focused
                && let Some(owner) = toggle_owner
            {
                crate::surfaces::browser::extensions::restore_popup_owner_focus_if_pane_focused(
                    s,
                    owner,
                    tx.focused(),
                );
            }
        })?;
        Ok(Val::UNDEFINED)
    });

    ext_method(ctx, obj, "ExtClosePopup", |_, _| {
        app_later("Browser.ExtClosePopup", |s, tx| {
            crate::surfaces::browser::extensions::dismiss_popup_preserving_focus(s, tx.focused());
        })?;
        Ok(Val::UNDEFINED)
    });

    ext_async(ctx, obj, "ExtStageStoreAsync", |ctx, args, done| {
        let url = arg_str(ctx, args, 0)?;
        let stored = decode_stored(ctx, arg_val(args, 1));
        app_later("Browser.ExtStageStoreAsync", move |s, _| {
            let core = s.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
            spawn_stage(core, ExtensionSource::Store, done, move |mgr| {
                mgr.stage_store_install(&url, CHROME_STORE_VERSION, &stored)
            });
        })
    })?;
    ext_async(ctx, obj, "ExtStageBrowserAsync", |ctx, args, done| {
        let browser_id = arg_str(ctx, args, 0)?;
        let profile_id = arg_str(ctx, args, 1)?;
        let ext_id = arg_str(ctx, args, 2)?;
        let stored = decode_stored(ctx, arg_val(args, 3));
        app_later("Browser.ExtStageBrowserAsync", move |s, _| {
            let core = s.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
            let dirs = platform_dirs();
            spawn_stage(core, ExtensionSource::Browser, done, move |mgr| {
                mgr.stage_browser_install(&dirs, &browser_id, &profile_id, &ext_id, &stored)
            });
        })
    })?;
    ext_async(ctx, obj, "ExtStageFolderAsync", |ctx, args, done| {
        let title = arg_str(ctx, args, 0)?;
        let stored = decode_stored(ctx, arg_val(args, 1));
        app_later("Browser.ExtStageFolderAsync", move |s, tx| {
            let opts = FileDialogOptions { title, ..Default::default() };
            let core = s.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
            tx.open_folder(opts, move |_app: &mut App, picked, _tx: &mut Tx| {
                let Ok(Some(folder)) = picked else {
                    return done.complete(map([("type", Data::String("cancelled".into()))]));
                };
                spawn_stage(core, ExtensionSource::Folder, done, move |mgr| {
                    mgr.stage_folder_install(&folder, &stored)
                });
            });
        })
    })?;
    ext_async(ctx, obj, "ExtApproveAsync", approve_review)?;
    Ok(())
}

fn begin_stage(
    core: &Arc<Mutex<ExtInstallCore>>,
    mgr: &ExtensionManager,
    source: ExtensionSource,
) -> Option<u64> {
    let mut guard = lock_core(core);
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

fn approve_review(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let token = arg_str(ctx, args, 0)?;
    let mut stored = decode_stored(ctx, arg_val(args, 1));
    app_later("Browser.ExtApproveAsync", move |s, _| {
        let Ok(mgr) = manager() else {
            return done.complete(failed_data(InstallFailure::Load));
        };
        let core = s.kernel.slots.get(&BROWSER_EXTENSIONS).core.clone();
        let (effects, staged_opt) = {
            let mut guard = lock_core(&core);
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
            let _ = lock_core(&core).step(InstallEvent::SwapFailed {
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
                let _ = lock_core(&core).step(InstallEvent::SwapSucceeded);
                let ext_json = serde_json::to_value(&swap.profile).unwrap_or(serde_json::Value::Null);
                let recs_json = records_json(&stored);
                done.complete(map([
                    ("type", Data::String("installed".into())),
                    ("extension", json_into_data(ext_json)),
                    ("records", json_into_data(recs_json)),
                ]));
            }
            Err(reason) => {
                let effects = lock_core(&core).step(InstallEvent::SwapFailed { reason, message: None });
                run_cleanup_effects(&mgr, &effects);
                done.complete(failed_data(reason));
            }
        });
    })
}
