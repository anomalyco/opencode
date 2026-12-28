//! Native JS bindings for `browser_pane::history::HistoryStore` and read-only user-explicit
//! browser history import (`UP-106` `#65073`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use browser_pane::cookies::BrowserEngineKind;
use browser_pane::cookies::icons::AppIcon;
use browser_pane::cookies::sources::source_history_database;
use browser_pane::history::{
    FoundPage, HistoryStore, ImportEngine, PageVisit, read_profile_history_in,
    sweep_stale_import_dirs,
};
use opencode_feature_browser::{
    HistoryLoadMode, HistoryOpenResult, HistoryOpenWaitState, HistoryOpenWaiter, HistorySlot,
    PendingHistory, PendingHistoryOp,
};
use opencode_plugin_runtime::js::{
    Completer, Data, DirectArgs, HostCtx, JsResult, Val, arg_opt_bool, arg_opt_str, arg_opt_u64,
    arg_str, arg_u64, arg_val, data_to_val, make_bytes, map, method, record,
};
use rune::Tracked;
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

/// Maximum time explicit synchronous ops (`Clear`, `Forget`, `Import`) wait on an in-flight
/// background history open before reporting failure honestly.
const WAIT_OPEN_TIMEOUT: Duration = Duration::from_secs(5);
/// Wait budget for interactive reads and normal quit flushes when an off-UI `Write` job is in
/// flight — above SQLite's 250 ms `busy_timeout` plus small write headroom so contention with a
/// `TRUNCATE` WAL checkpoint keeps read-your-writes consistency, without blocking on slow `Open` /
/// `Prepare` loads.
const WAIT_WRITE_TIMEOUT: Duration = Duration::from_millis(350);
/// Tighter wait budget for flushing an in-flight off-UI `Write` during an updater handoff quit so
/// update restarts stay fast.
const WAIT_HANDOFF_QUIT_TIMEOUT: Duration = Duration::from_millis(100);

type OpenTask = (u64, Arc<HistoryOpenWaiter>, OpenJob);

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

fn publish_waiter(waiter: &HistoryOpenWaiter, result: HistoryOpenResult) {
    {
        let mut guard = waiter.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(&*guard, HistoryOpenWaitState::Running) {
            *guard = HistoryOpenWaitState::Done(Some(result));
        }
    }
    waiter.ready.notify_all();
}

fn active_writes() -> &'static Mutex<Vec<u64>> {
    static ACTIVE: OnceLock<Mutex<Vec<u64>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(Vec::new()))
}

fn mark_active_write(id: u64) { let mut g = active_writes().lock().unwrap_or_else(|e| e.into_inner()); g.push(id); }
fn unmark_active_write(id: u64) { let mut g = active_writes().lock().unwrap_or_else(|e| e.into_inner()); if let Some(p) = g.iter().position(|&x| x == id) { g.swap_remove(p); } }
fn is_active_write(id: u64) -> bool { let g = active_writes().lock().unwrap_or_else(|e| e.into_inner()); g.contains(&id) }

fn take_waiter(waiter: &HistoryOpenWaiter) -> Option<HistoryOpenResult> {
    let mut guard = waiter.state.lock().unwrap_or_else(|e| e.into_inner());
    match &mut *guard {
        HistoryOpenWaitState::Done(res) => res.take(),
        HistoryOpenWaitState::Running => None,
    }
}

fn wait_for_open(waiter: &HistoryOpenWaiter, timeout: Duration) -> Option<HistoryOpenResult> {
    let guard = waiter.state.lock().unwrap_or_else(|e| e.into_inner());
    let (mut guard, _) = waiter
        .ready
        .wait_timeout_while(guard, timeout, |s| matches!(s, HistoryOpenWaitState::Running))
        .unwrap_or_else(|e| e.into_inner());
    match &mut *guard {
        HistoryOpenWaitState::Done(res) => res.take(),
        HistoryOpenWaitState::Running => None,
    }
}

struct WorkerGuard {
    waiter: Option<Arc<HistoryOpenWaiter>>,
    write_id: Option<u64>,
    notify: Option<Box<dyn FnOnce() + Send>>,
}

impl WorkerGuard {
    fn finish(&mut self, result: HistoryOpenResult) {
        if let Some(waiter) = self.waiter.take() { publish_waiter(&waiter, result); }
        // Remove after `publish_waiter` so a reader observing `!is_active_write` sees `Done`.
        if let Some(write_id) = self.write_id.take() { unmark_active_write(write_id); }
        if let Some(notify) = self.notify.take() { notify(); }
    }

    fn complete(mut self, result: HistoryOpenResult) { self.finish(result); }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if self.waiter.is_some() || self.write_id.is_some() || self.notify.is_some() {
            self.finish(Err("history worker panicked".into()));
        }
    }
}

enum OpenJob {
    Open { dir: PathBuf, scratch: Option<PathBuf>, prepare: bool },
    Prepare { store: Box<HistoryStore>, scratch: Option<PathBuf> },
    Write { store: Box<HistoryStore>, ops: Vec<PendingHistoryOp> },
}

enum SyncOp { Remove(String), Clear, Add(Vec<PageVisit>) }

enum SyncResult { Bool(bool), Imported(Result<usize, String>) }

impl SyncOp {
    fn apply(self, store: &mut HistoryStore) -> SyncResult {
        match self {
            Self::Remove(url) => SyncResult::Bool(store.remove(&url)),
            Self::Clear => SyncResult::Bool(store.clear().is_ok()),
            Self::Add(pages) => SyncResult::Imported(store.add(&pages)),
        }
    }

    fn err(self, msg: &str) -> SyncResult {
        match self {
            Self::Remove(_) | Self::Clear => SyncResult::Bool(false),
            Self::Add(_) => SyncResult::Imported(Err(msg.into())),
        }
    }
}

fn apply_pending_op(store: &mut HistoryStore, op: PendingHistoryOp) {
    match op {
        PendingHistoryOp::Visit { url, title, typed } => store.visit(&url, &title, typed),
        PendingHistoryOp::Retitle { url, title } => store.retitle(&url, &title),
        PendingHistoryOp::Adopt(pairs) => store.adopt(&pairs),
    }
}

fn apply_pending_ops(store: &mut HistoryStore, ops: Vec<PendingHistoryOp>) {
    if ops.len() > 1 {
        store.write_batch(|s| { for op in ops { apply_pending_op(s, op); } });
    } else if let Some(op) = ops.into_iter().next() {
        apply_pending_op(store, op);
    }
}

fn open_sync(dir: Option<&Path>, scratch: Option<&Path>, prepare: bool) -> HistoryOpenResult {
    if let Some(scratch) = scratch { sweep_stale_import_dirs(scratch); }
    let mut store = match dir.and_then(|d| HistoryStore::open(d).ok()) {
        Some(store) => store,
        None => HistoryStore::open_in_memory()?,
    };
    if prepare { store.prepare(); }
    Ok(Box::new(store))
}

fn run_open_job(job: OpenJob) -> HistoryOpenResult {
    match job {
        OpenJob::Open { dir, scratch, prepare } => open_sync(Some(&dir), scratch.as_deref(), prepare),
        OpenJob::Prepare { mut store, scratch } => {
            if let Some(scratch) = scratch.as_deref() { sweep_stale_import_dirs(scratch); }
            store.prepare();
            Ok(store)
        }
        OpenJob::Write { mut store, ops } => { apply_pending_ops(&mut store, ops); Ok(store) }
    }
}

fn start_loading(slot: &mut Option<HistorySlot>, mode: HistoryLoadMode) -> (u64, Arc<HistoryOpenWaiter>) {
    let id = next_load_id();
    let waiter = Arc::new(HistoryOpenWaiter::default());
    *slot = Some(HistorySlot::Loading(Box::new(PendingHistory {
        id,
        mode,
        ops: Vec::new(),
        waiter: Arc::clone(&waiter),
    })));
    (id, waiter)
}

fn begin_open_slot(app: &App, slot: &mut Option<HistorySlot>, mode: HistoryLoadMode, sync_sweep: bool) -> Option<OpenTask> {
    let prepare = mode == HistoryLoadMode::Preparing;
    match (app.live(), persist_dir()) {
        (true, Some(dir)) => {
            let (id, waiter) = start_loading(slot, mode);
            let scratch = prepare.then(take_import_scratch).flatten();
            Some((id, waiter, OpenJob::Open { dir, scratch, prepare }))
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

fn spawn_open_job(app: &App, id: u64, waiter: Arc<HistoryOpenWaiter>, job: OpenJob) -> Result<(), OpenJob> {
    let deliver = app.deliverer();
    let deliver_waiter = Arc::clone(&waiter);
    let write_id = matches!(job, OpenJob::Write { .. }).then_some(id);
    let task_name = if write_id.is_some() { "browser-history-write" } else { "browser-history-open" };
    if let Some(wid) = write_id { mark_active_write(wid); }
    let slot = Arc::new(Mutex::new(Some(job)));
    let worker = Arc::clone(&slot);
    if rune::task::spawn_background(task_name, move || {
        let Some(job) = take_locked(&worker) else { if let Some(wid) = write_id { unmark_active_write(wid); } return; };
        let guard = WorkerGuard {
            waiter: Some(waiter),
            write_id,
            notify: Some(Box::new(move || {
                deliver(Box::new(move |s, _| finish_load(s, id, &deliver_waiter)));
            })),
        };
        guard.complete(run_open_job(job));
    })
    .is_ok()
    {
        return Ok(());
    }
    if let Some(wid) = write_id { unmark_active_write(wid); }
    match take_locked(&slot) { Some(job) => Err(job), None => Ok(()) }
}

fn step_load_complete(slot: &mut Option<HistorySlot>, id: u64, result: HistoryOpenResult, offload: bool) -> Option<OpenTask> {
    if !matches!(slot.as_ref(), Some(HistorySlot::Loading(p)) if p.id == id) {
        return None;
    }
    let Some(HistorySlot::Loading(pending)) = slot.take() else { return None };
    let Ok(mut store) = result else {
        *slot = Some(HistorySlot::Failed);
        return None;
    };
    let want_prepare = pending.mode == HistoryLoadMode::OpenThenPrepare && !store.is_index_loaded();
    if offload && !pending.ops.is_empty() && is_on_disk(&store) {
        let mode = if want_prepare { HistoryLoadMode::OpenThenPrepare } else { HistoryLoadMode::OpenOnly };
        let (next_id, next_waiter) = start_loading(slot, mode);
        return Some((next_id, next_waiter, OpenJob::Write { store, ops: pending.ops }));
    }
    apply_pending_ops(&mut store, pending.ops);
    if want_prepare {
        if offload && is_on_disk(&store) {
            let (next_id, next_waiter) = start_loading(slot, HistoryLoadMode::Preparing);
            return Some((next_id, next_waiter, OpenJob::Prepare { store, scratch: take_import_scratch() }));
        }
        store.prepare();
    }
    *slot = Some(HistorySlot::Ready(store));
    None
}

fn finish_load(s: &App, id: u64, waiter: &HistoryOpenWaiter) {
    let Some(result) = take_waiter(waiter) else { return };
    let follow_up = {
        let Ok(mut cell) = Tracked::untracked(&s.workspace_panes.browser).history.try_borrow_mut() else { return };
        step_load_complete(&mut cell, id, result, s.live())
    };
    if let Some(task) = follow_up { launch_or_fallback(s, task); }
}

fn launch_or_fallback(app: &App, (id, waiter, job): OpenTask) -> bool {
    let Err(job) = spawn_open_job(app, id, waiter, job) else { return false };
    let result = run_open_job(job);
    if let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() {
        step_load_complete(&mut cell, id, result, false);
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
                let (id, waiter) = start_loading(slot, HistoryLoadMode::OpenOnly);
                (id, waiter, OpenJob::Open { dir, scratch: None, prepare: false })
            })
        });
    if let Some(task) = launch { launch_or_fallback(app, task); }
}

/// Ensures the store and its `PageIndex` are ready, starting an off-UI open/prepare when live and
/// backed by disk. Returns `true` when `Ready` for immediate use.
fn ensure_prepared(app: &App, sync_sweep: bool) -> bool {
    let launch = {
        let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() else { return false };
        let slot: &mut Option<HistorySlot> = &mut cell;
        if slot.is_none() {
            match begin_open_slot(app, slot, HistoryLoadMode::Preparing, sync_sweep) {
                Some(task) => task,
                None => return matches!(slot.as_ref(), Some(HistorySlot::Ready(_))),
            }
        } else if app.live()
            && matches!(slot.as_ref(), Some(HistorySlot::Ready(s)) if !s.is_index_loaded() && is_on_disk(s))
        {
            let Some(HistorySlot::Ready(store)) = slot.take() else { return false };
            let (id, waiter) = start_loading(slot, HistoryLoadMode::Preparing);
            (id, waiter, OpenJob::Prepare { store, scratch: take_import_scratch() })
        } else {
            return match slot.as_mut() {
                Some(HistorySlot::Loading(pending)) => {
                    if pending.mode == HistoryLoadMode::OpenOnly { pending.mode = HistoryLoadMode::OpenThenPrepare; }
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
    launch_or_fallback(app, launch) && slot_is_ready(app)
}

fn reclaim_write_or_done(app: &App, timeout: Duration) {
    let waiting = {
        let Ok(cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow() else { return };
        let Some(HistorySlot::Loading(pending)) = cell.as_ref() else { return };
        (pending.id, Arc::clone(&pending.waiter))
    };
    let result = if is_active_write(waiting.0) { wait_for_open(&waiting.1, timeout) } else { take_waiter(&waiting.1) };
    let Some(result) = result else { return };
    let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() else { return };
    let slot: &mut Option<HistorySlot> = &mut cell;
    if !matches!(slot.as_ref(), Some(HistorySlot::Loading(p)) if p.id == waiting.0) { return; }
    let Some(HistorySlot::Loading(pending)) = slot.take() else { return };
    *slot = Some(match result {
        Ok(mut store) => { apply_pending_ops(&mut store, pending.ops); HistorySlot::Ready(store) }
        Err(_) => HistorySlot::Failed,
    });
}

/// Reclaims an in-flight off-UI `Write` (or already-finished load) within a bounded timeout —
/// never blocking on a slow `Open` / `Prepare` — applies queued [`PendingHistory`] ops via
/// `apply_pending_ops`, and clears the slot before quit or close.
pub(crate) fn flush_on_quit(app: &App) {
    let timeout = if crate::updater::handoff_quit() { WAIT_HANDOFF_QUIT_TIMEOUT } else { WAIT_WRITE_TIMEOUT };
    reclaim_write_or_done(app, timeout);
    if let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() {
        *cell = None;
    }
}

fn search_history(app: &App, query: &str, cap: usize) -> Vec<FoundPage> {
    reclaim_write_or_done(app, WAIT_WRITE_TIMEOUT);
    if !ensure_prepared(app, false) { return Vec::new(); }
    let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() else { return Vec::new() };
    match cell.as_mut() {
        Some(HistorySlot::Ready(store)) => store.search(query, cap),
        _ => Vec::new(),
    }
}

fn dispatch_op(app: &App, op: PendingHistoryOp) {
    let launch = {
        let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() else { return };
        let slot: &mut Option<HistorySlot> = &mut cell;
        let launched = slot.is_none().then(|| begin_open_slot(app, slot, HistoryLoadMode::OpenOnly, false)).flatten();
        if launched.is_none() && app.live() && matches!(slot.as_ref(), Some(HistorySlot::Ready(s)) if is_on_disk(s)) {
            let Some(HistorySlot::Ready(store)) = slot.take() else { return };
            let (id, waiter) = start_loading(slot, HistoryLoadMode::OpenOnly);
            Some((id, waiter, OpenJob::Write { store, ops: vec![op] }))
        } else {
            match slot.as_mut() {
                Some(HistorySlot::Ready(store)) => { apply_pending_op(store, op); return; }
                Some(HistorySlot::Loading(pending)) => { pending.push(op); launched }
                Some(HistorySlot::Failed) | None => return,
            }
        }
    };
    if let Some(task) = launch { launch_or_fallback(app, task); }
}

/// Runs an explicit user operation (`Clear`, `Forget`, `Import`) synchronously for exact results:
/// opens directly without `load_index` when unopened, or drops the `RefCell` borrow and waits on
/// any in-flight background worker (replaying buffered ops first, keeping only `Adopt` before
/// `Clear`) so no privacy-sensitive clear is dropped on close or misreported on error.
fn run_sync_op(app: &App, op: SyncOp) -> SyncResult {
    const UNAVAILABLE: &str = "History store unavailable";
    let waiting = {
        let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() else {
            return op.err(UNAVAILABLE);
        };
        let slot: &mut Option<HistorySlot> = &mut cell;
        if slot.is_none() {
            let dir = persist_dir();
            *slot = Some(match open_sync(dir.as_deref(), None, false) {
                Ok(store) => HistorySlot::Ready(store),
                Err(_) => HistorySlot::Failed,
            });
        }
        match slot.as_mut() {
            Some(HistorySlot::Ready(store)) => return op.apply(store),
            Some(HistorySlot::Loading(pending)) => (pending.id, Arc::clone(&pending.waiter)),
            Some(HistorySlot::Failed) | None => return op.err(UNAVAILABLE),
        }
    };
    let Some(result) = wait_for_open(&waiting.1, WAIT_OPEN_TIMEOUT) else {
        return op.err("Timed out waiting for history store");
    };
    let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() else {
        return op.err(UNAVAILABLE);
    };
    let slot: &mut Option<HistorySlot> = &mut cell;
    if matches!(slot.as_ref(), Some(HistorySlot::Loading(p)) if p.id == waiting.0) {
        let Some(HistorySlot::Loading(pending)) = slot.take() else { return op.err(UNAVAILABLE) };
        match result {
            Ok(mut store) => {
                let is_clear = matches!(op, SyncOp::Clear);
                let replay = pending.ops.into_iter().filter(|b| !is_clear || matches!(b, PendingHistoryOp::Adopt(_))).collect();
                apply_pending_ops(&mut store, replay);
                let out = op.apply(&mut store);
                *slot = Some(HistorySlot::Ready(store));
                return out;
            }
            Err(_) => {
                *slot = Some(HistorySlot::Failed);
                return op.err(UNAVAILABLE);
            }
        }
    }
    match slot.as_mut() {
        Some(HistorySlot::Ready(store)) => op.apply(store),
        _ => op.err(UNAVAILABLE),
    }
}

fn run_sync_bool(app: &App, op: SyncOp) -> bool { matches!(run_sync_op(app, op), SyncResult::Bool(true)) }

fn count_history(app: &App) -> i64 {
    reclaim_write_or_done(app, WAIT_WRITE_TIMEOUT);
    let launch = {
        let Ok(mut cell) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow_mut() else { return 0 };
        let slot: &mut Option<HistorySlot> = &mut cell;
        let launched = slot.is_none().then(|| begin_open_slot(app, slot, HistoryLoadMode::OpenOnly, false)).flatten();
        match launched {
            Some(task) => task,
            None => return match slot.as_ref() { Some(HistorySlot::Ready(s)) => s.count() as i64, _ => 0 },
        }
    };
    if launch_or_fallback(app, launch)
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
        with_app(what, |app| match run_sync_op(app, SyncOp::Add(pages)) {
            SyncResult::Imported(res) => Ok(res),
            SyncResult::Bool(_) => Ok(Err("History store unavailable".into())),
        })?
    };
    let out = match res {
        Ok(count) => map([("imported", Data::Number(count as f64))]),
        Err(err) => err_data(err),
    };
    Ok(data_to_val(ctx, &out))
}

pub(super) fn service_methods(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    builtin_method(ctx, obj, "HistoryPrepare", "Browser.HistoryPrepare", |_, _, what| {
        with_app(what, |app| { ensure_prepared(app, true); Ok(()) })?;
        Ok(Val::UNDEFINED)
    });
    builtin_method(ctx, obj, "HistorySearch", "Browser.HistorySearch", |ctx, args, what| {
        let query = arg_str(ctx, args, 0)?;
        let cap = arg_opt_u64(args, 1)?.map_or(8, |n| (n as usize).min(32));
        let found = with_app(what, |app| Ok(search_history(app, &query, cap)))?;
        let arr = ctx.new_array(found.len());
        for p in found {
            let item = record(ctx, 3, |r| {
                r.str("url", &p.url);
                r.str("title", &p.title);
                r.num("score", p.score);
            });
            ctx.array_push(arr, item);
        }
        Ok(arr)
    });
    builtin_method(ctx, obj, "HistoryVisit", "Browser.HistoryVisit", |ctx, args, what| {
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
    builtin_method(ctx, obj, "HistoryRetitle", "Browser.HistoryRetitle", |ctx, args, what| {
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
    builtin_method(ctx, obj, "HistoryAdopt", "Browser.HistoryAdopt", |ctx, args, what| {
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
    builtin_method(ctx, obj, "HistoryForget", "Browser.HistoryForget", |ctx, args, what| {
        let url = arg_str(ctx, args, 0)?;
        Ok(Val::bool(with_app(what, |app| Ok(run_sync_bool(app, SyncOp::Remove(url))))?))
    });
    builtin_method(ctx, obj, "HistoryClear", "Browser.HistoryClear", |_, _, what| {
        Ok(Val::bool(with_app(what, |app| Ok(run_sync_bool(app, SyncOp::Clear)))?))
    });
    builtin_method(ctx, obj, "HistoryCount", "Browser.HistoryCount", |_, _, what| {
        Ok(Val::from(with_app(what, |app| Ok(count_history(app)))?))
    });
    // Official's list of browsers and their profiles (`profile/sources.ts:60-143,349-423`): a
    // profile counts when it has a cookie database, named from `Local State` or `profiles.ini`.
    // Nothing until the first listing is in, so the page can tell "not listed yet" from "none"
    // (`jobs.ts:313` `sourcesLoaded`).
    super::devtools::builtin_render_method(ctx, obj, "HistoryImportSources", "Browser.HistoryImportSources", |ctx, _, what| {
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
    super::devtools::builtin_render_method(ctx, obj, "HistoryImportIcon", "Browser.HistoryImportIcon", |ctx, args, what| {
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
    builtin_method(ctx, obj, "HistoryImportProfile", "Browser.HistoryImportProfile", |ctx, args, what| {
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
