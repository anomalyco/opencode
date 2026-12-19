//! Native JS bindings for `browser_pane::history::HistoryStore` and read-only user-explicit
//! browser history import (`UP-106` `#65073`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use browser_pane::cookies::BrowserEngineKind;
use browser_pane::cookies::icons::AppIcon;
use browser_pane::cookies::sources::source_history_database;
use browser_pane::history::{
    FoundPage, HistoryStore, ImportEngine, PageVisit, read_profile_history_in,
    sweep_stale_import_dirs,
};
use opencode_feature_browser::{HistoryLoadMode, HistorySlot, PendingHistory, PendingHistoryOp};
use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsResult, Val, arg_opt_bool, arg_opt_str, arg_opt_u64,
    arg_str, arg_u64, arg_val, data_to_val, make_bytes, map, method,
};
use rune::{Tracked, Tx};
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

fn next_load_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn take_import_scratch() -> Option<PathBuf> {
    static SWEPT: AtomicBool = AtomicBool::new(false);
    let dir = import_scratch_dir()?;
    (!SWEPT.swap(true, Ordering::AcqRel)).then_some(dir)
}

fn persist_dir() -> Option<PathBuf> {
    let can_persist = crate::attended() && opencode_storage::holds_profile() == Some(true);
    can_persist.then(|| crate::dirs::data().map(|d| d.join("browser"))).flatten()
}

fn is_on_disk(store: &HistoryStore) -> bool { !store.path().as_os_str().is_empty() }

fn take_locked<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    guard.take()
}

enum OpenJob {
    Open { dir: PathBuf, scratch: Option<PathBuf>, prepare: bool },
    Prepare { store: Box<HistoryStore>, scratch: Option<PathBuf> },
}

#[derive(Clone, Copy)]
enum OpKind { Unit, Bool, Add(usize) }

enum OpResult { Unit, Bool(bool), Imported(Result<usize, String>) }

enum LoadTransition { Ignore, FollowUpPrepare { id: u64, store: Box<HistoryStore> }, Ready(bool), Failed }

fn op_kind(op: &PendingHistoryOp) -> OpKind {
    match op {
        PendingHistoryOp::Visit { .. } | PendingHistoryOp::Retitle { .. } | PendingHistoryOp::Adopt(_) => OpKind::Unit,
        PendingHistoryOp::Remove(_) | PendingHistoryOp::Clear => OpKind::Bool,
        PendingHistoryOp::Add(pages) => OpKind::Add(pages.len()),
    }
}

fn op_result(kind: OpKind, accepted: bool, unavailable: bool) -> OpResult {
    match kind {
        OpKind::Unit => OpResult::Unit,
        OpKind::Bool => OpResult::Bool(accepted && !unavailable),
        OpKind::Add(len) if accepted && !unavailable => OpResult::Imported(Ok(len)),
        OpKind::Add(_) if unavailable => OpResult::Imported(Err("History store unavailable".into())),
        OpKind::Add(_) => OpResult::Imported(Err("Too many pending history imports".into())),
    }
}

fn apply_ready_op(store: &mut HistoryStore, op: PendingHistoryOp) -> OpResult {
    match op {
        PendingHistoryOp::Visit { url, title, typed } => { store.visit(&url, &title, typed); OpResult::Unit }
        PendingHistoryOp::Retitle { url, title } => { store.retitle(&url, &title); OpResult::Unit }
        PendingHistoryOp::Adopt(pairs) => { store.adopt(&pairs); OpResult::Unit }
        PendingHistoryOp::Remove(url) => OpResult::Bool(store.remove(&url)),
        PendingHistoryOp::Clear => OpResult::Bool(store.clear().is_ok()),
        PendingHistoryOp::Add(pages) => OpResult::Imported(store.add(&pages)),
    }
}

fn open_sync(dir: Option<&Path>, scratch: Option<&Path>, prepare: bool) -> Result<Box<HistoryStore>, String> {
    if let Some(scratch) = scratch { sweep_stale_import_dirs(scratch); }
    let mut store = match dir.and_then(|d| HistoryStore::open(d).ok()) {
        Some(store) => store,
        None => HistoryStore::open_in_memory()?,
    };
    if prepare { store.prepare(); }
    Ok(Box::new(store))
}

fn run_open_job(job: OpenJob) -> Result<Box<HistoryStore>, String> {
    match job {
        OpenJob::Open { dir, scratch, prepare } => open_sync(Some(&dir), scratch.as_deref(), prepare),
        OpenJob::Prepare { mut store, scratch } => {
            if let Some(scratch) = scratch.as_deref() { sweep_stale_import_dirs(scratch); }
            store.prepare();
            Ok(store)
        }
    }
}

fn start_loading(slot: &mut Option<HistorySlot>, mode: HistoryLoadMode, notify_search: bool) -> u64 {
    let id = next_load_id();
    *slot = Some(HistorySlot::Loading(Box::new(PendingHistory { id, mode, ops: Vec::new(), notify_search })));
    id
}

fn begin_open_slot(
    app: &App,
    slot: &mut Option<HistorySlot>,
    mode: HistoryLoadMode,
    notify_search: bool,
    sync_sweep: bool,
) -> Option<(u64, OpenJob)> {
    let prepare = mode == HistoryLoadMode::Preparing;
    match (app.live(), persist_dir()) {
        (true, Some(dir)) => {
            let id = start_loading(slot, mode, notify_search);
            let scratch = prepare.then(take_import_scratch).flatten();
            Some((id, OpenJob::Open { dir, scratch, prepare }))
        }
        (live, dir) => {
            let scratch = (sync_sweep && !live).then(take_import_scratch).flatten();
            *slot = Some(match open_sync(dir.as_deref(), scratch.as_deref(), prepare) {
                Ok(store) => HistorySlot::Ready(store),
                Err(_) => HistorySlot::Failed,
            });
            None
        }
    }
}

fn spawn_open_job(app: &App, id: u64, job: OpenJob) -> Result<(), OpenJob> {
    let deliver = app.deliverer();
    let slot = Arc::new(Mutex::new(Some(job)));
    let worker = Arc::clone(&slot);
    if rune::task::spawn_background("browser-history-open", move || {
        let Some(job) = take_locked(&worker) else { return };
        let result = run_open_job(job);
        deliver(Box::new(move |s, tx| finish_load(s, tx, id, result)));
    })
    .is_ok()
    {
        return Ok(());
    }
    match take_locked(&slot) { Some(job) => Err(job), None => Ok(()) }
}

fn step_load_complete(
    slot: &mut Option<HistorySlot>,
    id: u64,
    result: Result<Box<HistoryStore>, String>,
) -> LoadTransition {
    if !matches!(slot.as_ref(), Some(HistorySlot::Loading(p)) if p.id == id) {
        return LoadTransition::Ignore;
    }
    let Some(HistorySlot::Loading(pending)) = slot.take() else { return LoadTransition::Ignore };
    let Ok(mut store) = result else {
        *slot = Some(HistorySlot::Failed);
        return LoadTransition::Failed;
    };
    for op in pending.ops { apply_ready_op(&mut store, op); }
    if pending.mode == HistoryLoadMode::OpenThenPrepare && !store.is_index_loaded() {
        let next_id = start_loading(slot, HistoryLoadMode::Preparing, pending.notify_search);
        return LoadTransition::FollowUpPrepare { id: next_id, store };
    }
    *slot = Some(HistorySlot::Ready(store));
    LoadTransition::Ready(pending.notify_search)
}

fn notify_browser_history_ready(s: &mut App, tx: &mut Tx) {
    let count = Tracked::untracked(&s.plugins).list.len();
    let mut fired = false;
    for i in 0..count {
        let is_browser = {
            let p = &Tracked::untracked(&s.plugins).list[i];
            p.running() && p.half.is_builtin(crate::surfaces::browser::PLUGIN)
        };
        if is_browser {
            fired |= crate::plugin_host::fire_named(s, i, "Browser.Changed", Data::String(String::new()));
        }
    }
    if fired {
        crate::plugin_host::requests::carry_out(s, tx);
        tx.instant();
    }
}

fn finish_load(s: &mut App, tx: &mut Tx, id: u64, result: Result<Box<HistoryStore>, String>) {
    let transition = {
        let Ok(mut cell) = Tracked::untracked(&s.workspace_panes.browser).history.try_borrow_mut() else { return };
        step_load_complete(&mut cell, id, result)
    };
    match transition {
        LoadTransition::Ignore | LoadTransition::Failed | LoadTransition::Ready(false) => {}
        LoadTransition::Ready(true) => notify_browser_history_ready(s, tx),
        LoadTransition::FollowUpPrepare { id: next_id, store } => {
            if let Err(job) = spawn_open_job(s, next_id, OpenJob::Prepare { store, scratch: take_import_scratch() }) {
                let fallback = run_open_job(job);
                let notify = Tracked::untracked(&s.workspace_panes.browser)
                    .history
                    .try_borrow_mut()
                    .is_ok_and(|mut c| matches!(step_load_complete(&mut c, next_id, fallback), LoadTransition::Ready(true)));
                if notify { notify_browser_history_ready(s, tx); }
            }
        }
    }
}

fn launch_or_fallback(app: &App, id: u64, job: OpenJob) -> bool {
    let Err(job) = spawn_open_job(app, id, job) else { return false };
    let result = run_open_job(job);
    if let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() {
        step_load_complete(&mut cell, id, result);
    }
    true
}

fn slot_is_ready(app: &App) -> bool {
    Tracked::untracked(&app.workspace_panes.browser)
        .history
        .try_borrow()
        .is_ok_and(|c| matches!(c.as_ref(), Some(HistorySlot::Ready(_))))
}

fn warm_store(app: &App) {
    let launch = Tracked::untracked(&app.workspace_panes.browser)
        .history
        .try_borrow_mut()
        .ok()
        .and_then(|mut cell| {
            let slot: &mut Option<HistorySlot> = &mut cell;
            (slot.is_none() && app.live()).then(persist_dir).flatten().map(|dir| {
                let id = start_loading(slot, HistoryLoadMode::OpenOnly, false);
                (id, OpenJob::Open { dir, scratch: None, prepare: false })
            })
        });
    if let Some((id, job)) = launch { launch_or_fallback(app, id, job); }
}

/// Ensures the store and its `PageIndex` are ready, starting an off-UI open/prepare when live and
/// backed by disk. Returns `true` when `Ready` for immediate use.
fn ensure_prepared(app: &App, notify_search: bool, sync_sweep: bool) -> bool {
    let launch = {
        let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() else { return false };
        let slot: &mut Option<HistorySlot> = &mut cell;
        if slot.is_none() {
            match begin_open_slot(app, slot, HistoryLoadMode::Preparing, notify_search, sync_sweep) {
                Some(job) => job,
                None => return matches!(slot.as_ref(), Some(HistorySlot::Ready(_))),
            }
        } else if app.live()
            && matches!(slot.as_ref(), Some(HistorySlot::Ready(s)) if !s.is_index_loaded() && is_on_disk(s))
        {
            let Some(HistorySlot::Ready(store)) = slot.take() else { return false };
            let id = start_loading(slot, HistoryLoadMode::Preparing, notify_search);
            (id, OpenJob::Prepare { store, scratch: take_import_scratch() })
        } else {
            return match slot.as_mut() {
                Some(HistorySlot::Loading(pending)) => {
                    if pending.mode == HistoryLoadMode::OpenOnly { pending.mode = HistoryLoadMode::OpenThenPrepare; }
                    pending.notify_search |= notify_search;
                    false
                }
                Some(HistorySlot::Ready(store)) => {
                    if sync_sweep && !app.live() && let Some(scratch) = take_import_scratch() {
                        sweep_stale_import_dirs(&scratch);
                    }
                    store.prepare();
                    true
                }
                Some(HistorySlot::Failed) | None => false,
            };
        }
    };
    launch_or_fallback(app, launch.0, launch.1) && slot_is_ready(app)
}

fn search_history(app: &App, query: &str, cap: usize) -> Vec<FoundPage> {
    if !ensure_prepared(app, true, false) { return Vec::new(); }
    let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() else { return Vec::new() };
    match cell.as_mut() {
        Some(HistorySlot::Ready(store)) => store.search(query, cap),
        _ => Vec::new(),
    }
}

fn dispatch_op(app: &App, op: PendingHistoryOp) -> OpResult {
    let kind = op_kind(&op);
    let launch = {
        let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() else {
            return op_result(kind, false, true);
        };
        let slot: &mut Option<HistorySlot> = &mut cell;
        let launched = slot.is_none().then(|| begin_open_slot(app, slot, HistoryLoadMode::OpenOnly, false, false)).flatten();
        match slot.as_mut() {
            Some(HistorySlot::Ready(store)) => return apply_ready_op(store, op),
            Some(HistorySlot::Loading(pending)) => {
                let res = op_result(kind, pending.push(op), false);
                match launched { Some((id, job)) => (id, job, res), None => return res }
            }
            Some(HistorySlot::Failed) | None => return op_result(kind, false, true),
        }
    };
    if launch_or_fallback(app, launch.0, launch.1) && !slot_is_ready(app) {
        return op_result(kind, false, true);
    }
    launch.2
}

fn dispatch_bool(app: &App, op: PendingHistoryOp) -> bool { matches!(dispatch_op(app, op), OpResult::Bool(true)) }

fn count_history(app: &App) -> i64 {
    let launch = {
        let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() else { return 0 };
        let slot: &mut Option<HistorySlot> = &mut cell;
        let launched = slot.is_none().then(|| begin_open_slot(app, slot, HistoryLoadMode::OpenOnly, false, false)).flatten();
        match launched {
            Some(job) => job,
            None => return match slot.as_ref() { Some(HistorySlot::Ready(s)) => s.count() as i64, _ => 0 },
        }
    };
    if launch_or_fallback(app, launch.0, launch.1)
        && let Ok(cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow()
        && let Some(HistorySlot::Ready(store)) = cell.as_ref()
    {
        return store.count() as i64;
    }
    0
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

fn apply_imported_pages(ctx: &mut HostCtx<'_>, what: &str, pages: Vec<PageVisit>) -> JsResult<Val> {
    let res = if pages.is_empty() {
        Ok(0)
    } else {
        with_app(what, |app| match dispatch_op(app, PendingHistoryOp::Add(pages)) {
            OpResult::Imported(res) => Ok(res),
            OpResult::Unit | OpResult::Bool(_) => Ok(Err("History store unavailable".into())),
        })?
    };
    let out = match res {
        Ok(count) => map([("imported", Data::Number(count as f64))]),
        Err(err) => err_data(err),
    };
    Ok(data_to_val(ctx, &out))
}

pub(super) fn service_methods(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    builtin_method(ctx, obj, "HistoryPrepare", |_, _, what| {
        with_app(what, |app| { ensure_prepared(app, false, true); Ok(()) })?;
        Ok(Val::UNDEFINED)
    });
    builtin_method(ctx, obj, "HistorySearch", |ctx, args, what| {
        let query = arg_str(ctx, args, 0)?;
        let cap = arg_opt_u64(args, 1)?.map_or(8, |n| (n as usize).min(32));
        let found = with_app(what, |app| Ok(search_history(app, &query, cap)))?;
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
                dispatch_op(app, PendingHistoryOp::Visit { url, title, typed: typed.unwrap_or(false) });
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
                dispatch_op(app, PendingHistoryOp::Retitle { url, title });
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
        with_app(what, |app| { dispatch_op(app, PendingHistoryOp::Adopt(pairs)); Ok(()) })?;
        Ok(Val::UNDEFINED)
    });
    builtin_method(ctx, obj, "HistoryForget", |ctx, args, what| {
        let url = arg_str(ctx, args, 0)?;
        Ok(Val::bool(with_app(what, |app| Ok(dispatch_bool(app, PendingHistoryOp::Remove(url))))?))
    });
    builtin_method(ctx, obj, "HistoryClear", |_, _, what| {
        Ok(Val::bool(with_app(what, |app| Ok(dispatch_bool(app, PendingHistoryOp::Clear)))?))
    });
    builtin_method(ctx, obj, "HistoryCount", |_, _, what| {
        Ok(Val::from(with_app(what, |app| Ok(count_history(app)))?))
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
            Ok(pages) => apply_imported_pages(ctx, what, pages),
            Err(err) => Ok(data_to_val(ctx, &err_data(err))),
        }
    });
    method(ctx, obj, "_HistoryApplyImport", |ctx, args| {
        require_builtin_browser(ctx, "Browser.HistoryImportProfileAsync")?;
        let token = arg_u64(args, 0)?;
        let Some(pages) = staged_imports().lock().unwrap_or_else(|e| e.into_inner()).remove(&token) else {
            return Ok(data_to_val(ctx, &err_data("Staged history import expired")));
        };
        apply_imported_pages(ctx, "Browser.HistoryImportProfileAsync", pages)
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
    cx::with_app(warm_store);
    let scratch = import_scratch_dir();
    let done_slot = Arc::new(Mutex::new(Some(done)));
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
