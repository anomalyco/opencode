//! Native JS bindings for `browser_pane::history::HistoryStore` and read-only user-explicit
//! browser history import (`UP-106` `#65073`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use browser_pane::cookies::BrowserEngineKind;
use browser_pane::cookies::icons::AppIcon;
use browser_pane::cookies::sources::source_history_database;
use browser_pane::history::{
    HistoryStore, ImportEngine, PageVisit, read_profile_history_in, sweep_stale_import_dirs,
};
use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsResult, Val, arg_opt_bool, arg_opt_str, arg_opt_u64,
    arg_str, arg_u64, arg_val, data_to_val, make_bytes, map, method,
};
use rustc_hash::FxHashMap;

use super::{App, Dep, builtin_method, cx, require_builtin_browser, with_app};

const HISTORY_IMPORT_ASYNC_WRAPPER: &str = r#"
return (function(raw, svc) {
  return function(b, p) {
    return raw(b, p).then(function(r) {
      if (r && typeof r === "object" && typeof r.token === "number") {
        return svc._HistoryApplyImport(r.token);
      }
      return r;
    });
  };
});
"#;

fn import_scratch_dir() -> Option<PathBuf> {
    crate::dirs::data().map(|d| d.join("browser").join("import-tmp"))
}

fn staged_imports() -> &'static Mutex<FxHashMap<u64, Vec<PageVisit>>> {
    static STAGED: OnceLock<Mutex<FxHashMap<u64, Vec<PageVisit>>>> = OnceLock::new();
    STAGED.get_or_init(|| Mutex::new(FxHashMap::default()))
}

fn next_import_token() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn err_data(msg: impl Into<String>) -> Data {
    map([("error", Data::String(msg.into()))])
}

fn with_store<R>(app: &App, f: impl FnOnce(&mut HistoryStore) -> R) -> Option<R> {
    let mut cell = app.workspace_panes.browser.history.borrow_mut();
    if cell.is_none() {
        let can_persist = crate::attended() && opencode_storage::holds_profile() == Some(true);
        let store = if can_persist {
            crate::dirs::data()
                .map(|d| d.join("browser"))
                .and_then(|dir| HistoryStore::open(&dir).ok())
                .or_else(|| HistoryStore::open_in_memory().ok())
        } else {
            HistoryStore::open_in_memory().ok()
        };
        *cell = store;
    }
    cell.as_mut().map(f)
}

fn is_recordable_tab_url(app: &App, url: &str, tab_id: Option<&str>) -> bool {
    if browser_pane::policy::destination_origin(url).is_none() {
        return false;
    }
    let Some(id) = tab_id.and_then(|s| s.parse::<u64>().ok()) else {
        return false;
    };
    app.workspace_panes.browser.host.tab(id).is_some_and(|tab| {
        !tab.context.is_isolated() && tab.preview.is_none() && !tab.prompts.agent_driven
    })
}

fn read_profile_pages(
    browser_id: &str,
    profile_id: &str,
    scratch: Option<&Path>,
) -> Result<Vec<PageVisit>, String> {
    // Resolved only through `list_sources()` ids, so a plugin never names a filesystem path.
    let Some((engine, db_path)) = source_history_database(browser_id, profile_id) else {
        return Err("Browser profile not found".into());
    };
    let engine = match engine {
        BrowserEngineKind::Chromium => ImportEngine::Chromium,
        BrowserEngineKind::Firefox => ImportEngine::Firefox,
        BrowserEngineKind::Safari => ImportEngine::Safari,
    };
    read_profile_history_in(engine, Path::new(&db_path), scratch)
}

fn apply_imported_pages(ctx: &mut HostCtx<'_>, what: &str, pages: &[PageVisit]) -> JsResult<Val> {
    let res = with_app(what, |app| {
        Ok(with_store(app, |store| store.add(pages))
            .unwrap_or_else(|| Err("History store unavailable".into())))
    })?;
    let out = match res {
        Ok(count) => map([("imported", Data::Number(count as f64))]),
        Err(err) => err_data(err),
    };
    Ok(data_to_val(ctx, &out))
}

pub(super) fn service_methods(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    builtin_method(ctx, obj, "HistoryPrepare", |_, _, what| {
        if let Some(dir) = import_scratch_dir() {
            sweep_stale_import_dirs(&dir);
        }
        with_app(what, |app| {
            with_store(app, |store| store.prepare());
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });
    builtin_method(ctx, obj, "HistorySearch", |ctx, args, what| {
        let query = arg_str(ctx, args, 0)?;
        let cap = arg_opt_u64(args, 1)?.map_or(8, |n| (n as usize).min(32));
        let found = with_app(what, |app| {
            Ok(with_store(app, |store| store.search(&query, cap)).unwrap_or_default())
        })?;
        let list: Vec<Data> = found
            .into_iter()
            .map(|p| {
                map([
                    ("url", Data::String(p.url)),
                    ("title", Data::String(p.title)),
                    ("score", Data::Number(p.score)),
                ])
            })
            .collect();
        Ok(data_to_val(ctx, &Data::List(list)))
    });
    builtin_method(ctx, obj, "HistoryVisit", |ctx, args, what| {
        let url = arg_str(ctx, args, 0)?;
        let title = arg_str(ctx, args, 1)?;
        let typed = arg_opt_bool(args, 2)?;
        let tab_id = arg_opt_str(ctx, args, 3)?;
        with_app(what, |app| {
            // Only record top-level HTTP(S) visits from a live default-context non-agent,
            // non-preview tab (never isolated/private/remote/preview/agent navigations).
            if is_recordable_tab_url(app, &url, tab_id.as_deref()) {
                with_store(app, |store| store.visit(&url, &title, typed.unwrap_or(false)));
            }
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });
    builtin_method(ctx, obj, "HistoryRetitle", |ctx, args, what| {
        let url = arg_str(ctx, args, 0)?;
        let title = arg_str(ctx, args, 1)?;
        let tab_id = arg_opt_str(ctx, args, 2)?;
        with_app(what, |app| {
            if is_recordable_tab_url(app, &url, tab_id.as_deref()) {
                with_store(app, |store| store.retitle(&url, &title));
            }
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });
    builtin_method(ctx, obj, "HistoryAdopt", |ctx, args, what| {
        let visits = arg_val(args, 0);
        let mut pairs: Vec<(String, String)> = Vec::new();
        if let Some(len) = ctx.array_len(visits) {
            let (k_url, k_title) = (ctx.key("url"), ctx.key("title"));
            for i in 0..len {
                let item = ctx.array_get(visits, i).unwrap_or(Val::UNDEFINED);
                if !ctx.is_object(item) {
                    continue;
                }
                let url = ctx.obj_get(item, k_url).and_then(|v| ctx.as_str(v)).unwrap_or_default();
                let title = ctx.obj_get(item, k_title).and_then(|v| ctx.as_str(v)).unwrap_or_default();
                if browser_pane::policy::destination_origin(&url).is_some() {
                    pairs.push((url, title));
                }
            }
        }
        with_app(what, |app| {
            with_store(app, |store| store.adopt(&pairs));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });
    builtin_method(ctx, obj, "HistoryForget", |ctx, args, what| {
        let url = arg_str(ctx, args, 0)?;
        Ok(Val::bool(with_app(what, |app| Ok(with_store(app, |s| s.remove(&url)).unwrap_or(false)))?))
    });
    builtin_method(ctx, obj, "HistoryClear", |_, _, what| {
        Ok(Val::bool(with_app(what, |app| Ok(with_store(app, |s| s.clear().is_ok()).unwrap_or(false)))?))
    });
    builtin_method(ctx, obj, "HistoryCount", |_, _, what| {
        Ok(Val::from(with_app(what, |app| Ok(with_store(app, |s| s.count() as i64).unwrap_or(0)))?))
    });
    // Official's list of browsers and their profiles (`profile/sources.ts:60-143,349-423`): a
    // profile counts when it has a cookie database, named from `Local State` or `profiles.ini`.
    // Nothing until the first listing is in, so the page can tell "not listed yet" from "none"
    // (`jobs.ts:313` `sourcesLoaded`).
    builtin_method(ctx, obj, "HistoryImportSources", |ctx, _, what| {
        // Listed off the UI thread; the page draws again when a listing lands.
        cx::read(Dep::Browser);
        let Some(sources) = with_app(what, |app| {
            Ok(app.workspace_panes.browser.app_icons.sources.get((*app.waker).clone()))
        })?
        else {
            return Ok(Val::NULL);
        };
        let list: Vec<Data> = sources
            .into_iter()
            .map(|b| {
                let profiles: Vec<Data> = b
                    .profiles
                    .into_iter()
                    .map(|p| map([("id", Data::String(p.id)), ("name", Data::String(p.name))]))
                    .collect();
                map([
                    ("id", Data::String(b.id)),
                    ("name", Data::String(b.name)),
                    ("engine", Data::String(engine_name(b.engine).into())),
                    ("profiles", Data::List(profiles)),
                ])
            })
            .collect();
        Ok(data_to_val(ctx, &Data::List(list)))
    });
    // The browser's own icon (`settings.tsx:108-111` `Identity image`): `["rgba", pixels, w, h]`,
    // `["png", bytes]`, `["none"]` when the browser has no application this knows or the OS no icon,
    // or `undefined` while it is still being read off the UI thread (`surfaces::browser::app_icons`).
    builtin_method(ctx, obj, "HistoryImportIcon", |ctx, args, what| {
        let source_id = arg_str(ctx, args, 0)?;
        cx::read(Dep::Browser);
        let Some(known) = with_app(what, |app| {
            Ok(app.workspace_panes.browser.app_icons.get(&source_id, (*app.waker).clone()))
        })?
        else {
            return Ok(Val::UNDEFINED);
        };
        let Some(icon) = known else {
            let none = ctx.new_str("none");
            return Ok(ctx.new_array_from(&[none]));
        };
        Ok(match &*icon {
            AppIcon::Rgba { width, height, pixels } => {
                let kind = ctx.new_str("rgba");
                let bytes = make_bytes(ctx, pixels.as_slice());
                ctx.new_array_from(&[kind, bytes, Val::num(f64::from(*width)), Val::num(f64::from(*height))])
            }
            AppIcon::Png(bytes) => {
                let kind = ctx.new_str("png");
                let buf = make_bytes(ctx, bytes.as_slice());
                ctx.new_array_from(&[kind, buf])
            }
        })
    });
    builtin_method(ctx, obj, "HistoryImportProfile", |ctx, args, what| {
        let browser_id = arg_str(ctx, args, 0)?;
        let profile_id = arg_str(ctx, args, 1)?;
        let scratch = import_scratch_dir();
        match read_profile_pages(&browser_id, &profile_id, scratch.as_deref()) {
            Ok(pages) => apply_imported_pages(ctx, what, &pages),
            Err(err) => Ok(data_to_val(ctx, &err_data(err))),
        }
    });
    method(ctx, obj, "_HistoryApplyImport", |ctx, args| {
        require_builtin_browser(ctx, "Browser.HistoryImportProfileAsync")?;
        let token = arg_u64(args, 0)?;
        let Some(pages) = staged_imports().lock().unwrap_or_else(|e| e.into_inner()).remove(&token) else {
            return Ok(data_to_val(ctx, &err_data("Staged history import expired")));
        };
        apply_imported_pages(ctx, "Browser.HistoryImportProfileAsync", &pages)
    });

    let raw_import = opencode_plugin_runtime::js::tracked_async_fn(
        ctx,
        "Browser.HistoryImportProfileAsync",
        import_profile_async,
    )?;
    let wrapped = opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=Browser.HistoryImportProfileAsync",
        HISTORY_IMPORT_ASYNC_WRAPPER,
        &[raw_import, obj],
    )?;
    let k_import = ctx.key("HistoryImportProfileAsync");
    ctx.obj_set(obj, k_import, wrapped);
    Ok(())
}

fn import_profile_async(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    require_builtin_browser(ctx, "Browser.HistoryImportProfileAsync")?;
    let browser_id = arg_str(ctx, args, 0)?;
    let profile_id = arg_str(ctx, args, 1)?;
    let scratch = import_scratch_dir();
    let done_slot = std::sync::Arc::new(Mutex::new(Some(done)));
    let thread_done = done_slot.clone();
    let finish = |slot: &Mutex<Option<Completer>>, data: Data| {
        if let Some(c) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            c.complete(data);
        }
    };
    let spawned = std::thread::Builder::new().name("opencode-hist-import".into()).spawn(move || {
        match read_profile_pages(&browser_id, &profile_id, scratch.as_deref()) {
            Ok(pages) => {
                let token = next_import_token();
                let mut map_guard = staged_imports().lock().unwrap_or_else(|e| e.into_inner());
                if map_guard.len() >= 8 {
                    map_guard.clear();
                }
                map_guard.insert(token, pages);
                drop(map_guard);
                finish(&thread_done, map([("token", Data::Integer(token as i64))]));
            }
            Err(err) => finish(&thread_done, err_data(err)),
        }
    });
    if spawned.is_err() {
        finish(&done_slot, err_data("Could not start history import thread"));
    }
    Ok(())
}

fn engine_name(engine: BrowserEngineKind) -> &'static str {
    match engine {
        BrowserEngineKind::Chromium => "chromium",
        BrowserEngineKind::Firefox => "firefox",
        BrowserEngineKind::Safari => "safari",
    }
}
