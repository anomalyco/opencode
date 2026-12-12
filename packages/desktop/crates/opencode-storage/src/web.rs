//! The `wasm32` backend: the browser's own stores behind the same path-free API, as Desktop's web
//! build keeps them (`packages/app/src/runtime/persistence/{storage,drafts}.ts`).
//!
//! - `localStorage` holds `state` (`<name>:<key>`, as Desktop's web `persisted()` does), window
//!   frames, plugin overrides and trust. It's read once, synchronously, at open: the whole state
//!   cache is in memory before the first frame. State writes go through Desktop's `WriteBehind`
//!   machine (250 ms); frames, plugin and trust write at once (they're tiny and rare).
//! - `IndexedDB` (`opencode-rune-storage`, v1) holds documents, blobs, the outbox, session
//!   previews and caches. Requests before the database opens wait in order and run once it does.
//!   Unreferenced blobs are swept by Desktop's `DraftGc` machine.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use rune_core::machine::Seq;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{IdbDatabase, IdbRequest, IdbTransaction, IdbTransactionMode};

use crate::cache::{Doc, DocsIndex, OutboxCache};
use crate::machine::draft_gc::{self, BLOB_GRACE_MS, DraftGcEffect, DraftGcEvent, DraftGcState, STARTUP_COLLECT_DELAY_MS};
use crate::machine::write_behind::{self as wb, WriteBehindEffect, WriteBehindEvent, WriteBehindState};
use crate::{Cmd, FlushReason, FlushReport, OutboxRow, Storage, WindowFrame};

const DB: &str = "opencode-rune-storage";
const STORES: [&str; 5] = ["documents", "blobs", "outbox", "previews", "caches"];
const FRAMES: &str = "rune.window_state";
const PLUGINS: &str = "rune.plugin";
const TRUST: &str = "rune.plugin_trust";
const STATE_MS: u64 = 250;

/// What the open read.
#[derive(Clone, Debug, Default)]
pub struct BootReport {
    pub keys: usize,
    pub micros: f64,
    pub error: Option<String>,
    /// Never set on the web (the browser's storage has no file to move aside); native's twin.
    pub damaged: Option<std::path::PathBuf>,
    pub created: bool,
    pub journal_replayed: bool,
}

type StateKey = (String, String);
type Value = Option<Arc<str>>;
type StateValue = (Value, u64);

pub(crate) struct Web {
    ls: Option<web_sys::Storage>,
    /// Active server base URL captured from `StorageConfig::app` (`app.sidecar.last()`), used to
    /// qualify `"sidecar"` IndexedDB preview/cache keys so `?server=A` and `?server=B` never collide.
    sidecar: Option<String>,
    pub(crate) idb: Idb,
    seq: Seq,
    state: WriteBehindState<StateKey, StateValue>,
    gc: DraftGcState,
    /// When this session last touched each blob (a blob put or referenced).
    pub(crate) touched: HashMap<String, i64>,
    pub(crate) cache: Arc<std::sync::Mutex<crate::cache::Cache>>,
}

/// The IndexedDB connection, as it opens.
pub(crate) enum Idb {
    Opening(Vec<Cmd>),
    Open(IdbDatabase),
    Failed,
}

pub(crate) struct Backend {
    web: Option<Rc<RefCell<Web>>>,
}

// SAFETY: wasm32-unknown-unknown has one thread; the Rc inside is never seen by another.
#[allow(unsafe_code)]
unsafe impl Send for Backend {}
// SAFETY: as above, one thread.
#[allow(unsafe_code)]
unsafe impl Sync for Backend {}

pub(crate) fn now_ms() -> i64 { js_sys::Date::now() as i64 }

enum ActiveWindows { Empty, Active(HashSet<String>) }

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn active_browser_namespace(sidecar: Option<&str>) -> Option<String> {
    let base = sidecar?.trim().trim_end_matches('/');
    if base.is_empty() { return None; }
    Some(format!("opencode.window.browser.{:016x}.dat", fnv1a_64(base.as_bytes())))
}

fn parse_window_ids(raw: &str) -> Option<Vec<String>> {
    let ids = serde_json::from_str::<Vec<String>>(raw).ok()?;
    Some(ids.into_iter().filter(|id| !id.is_empty()).map(|id| crate::window_namespace(&id)).collect())
}

fn read_active_windows(ls: Option<&web_sys::Storage>, sidecar: Option<&str>) -> ActiveWindows {
    let mut active = HashSet::new();
    active.insert("opencode.window.browser.dat".to_owned());
    if let Some(ns) = active_browser_namespace(sidecar) {
        active.insert(ns);
    }
    if let Some(raw) = ls.and_then(|ls| ls.get_item("opencode.settings:windowIds").ok().flatten())
        && let Some(names) = parse_window_ids(&raw)
    {
        if names.is_empty() { return ActiveWindows::Empty; }
        active.extend(names);
    }
    ActiveWindows::Active(active)
}

/// Defers only rows that never break boot-packet plugin coverage or `StateStore::items(&window_ns)`:
/// truly lazy plugin namespaces (`plugin.terminal`), cold boot rows (`rune.dev:plugins.contributions`),
/// and inactive other-server `opencode.window.browser.*` namespaces. Active windows and normal
/// `plugin.*` namespaces stay eager so `restore` and `BootPacket::plugin_value` are always exact.
fn is_lazy_web_row(name: &str, key: &str, active: &ActiveWindows) -> bool {
    crate::is_lazy_plugin_namespace(name)
        || crate::cache::is_cold_boot_row(name, key)
        || (name.starts_with("opencode.window.browser.") && matches!(active, ActiveWindows::Active(s) if !s.contains(name)))
}

fn normalize_sidecar(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().trim_end_matches('/').to_owned()).filter(|s| !s.is_empty())
}

fn preview_idb_key(sidecar: Option<&str>, server: &str, session: &str) -> String {
    let scope = match (server, sidecar) { ("sidecar", Some(base)) => base, _ => server };
    [scope, "\n", session].concat()
}

fn cache_idb_key(sidecar: Option<&str>, key: &str) -> String {
    match (sidecar, key.strip_prefix("rune.copy\nsidecar\n")) {
        (Some(base), Some(rest)) => ["rune.copy\n", base, "\n", rest].concat(),
        _ => key.to_owned(),
    }
}

fn rehydrate_keys(c: &mut crate::cache::Cache, ls: &web_sys::Storage, name: &str, keys: Vec<String>) {
    let (mut found, mut absent) = (BTreeMap::new(), Vec::new());
    for key in keys {
        match ls.get_item(&[name, ":", key.as_str()].concat()) {
            Ok(Some(v)) => { found.insert(key, Arc::<str>::from(v)); }
            Ok(None) => absent.push(key),
            Err(_) => {}
        }
    }
    c.rehydrate_web(name, found, &absent);
}

impl Storage {
    /// Opens the browser's stores: hot boot keys read from `localStorage` now, cold/lazy rows
    /// indexed as `StateVal::Stored` without `ls.get_item`, IndexedDB opening behind.
    pub fn open_web() -> (Storage, BootReport) { Self::open_web_with_sidecar(None) }

    fn open_web_with_sidecar(sidecar: Option<String>) -> (Storage, BootReport) {
        let start = js_sys::Date::now();
        let mut report = BootReport::default();
        let ls = web_sys::window().and_then(|w| w.local_storage().ok().flatten());
        let active_windows = read_active_windows(ls.as_ref(), sidecar.as_deref());
        let mut cache = crate::cache::Cache { complete: true, docs_index: DocsIndex::Loading, ..Default::default() };
        let mut rows: BTreeMap<String, BTreeMap<String, crate::cache::StateVal>> = BTreeMap::new();
        if let Some(ls) = &ls {
            for i in 0..ls.length().unwrap_or(0) {
                let Some(full) = ls.key(i).ok().flatten() else { continue };
                let Some((name, key)) = full.split_once(':') else { continue };
                if !(name.starts_with("opencode.") || name.starts_with("plugin.") || name.starts_with("rune.")) { continue; }
                if !matches!(name, FRAMES | PLUGINS | TRUST) && is_lazy_web_row(name, key, &active_windows) {
                    report.keys += 1;
                    rows.entry(name.to_owned()).or_default().insert(key.to_owned(), crate::cache::StateVal::Stored);
                    continue;
                }
                let Some(value) = ls.get_item(&full).ok().flatten() else { continue };
                report.keys += 1;
                match name {
                    FRAMES => if let Some(f) = serde_json::from_str(&value).ok().as_ref().and_then(WindowFrame::from_json) { cache.windows.insert(key.to_owned(), f); },
                    PLUGINS => { cache.plugins.insert(key.to_owned(), value == "1"); }
                    TRUST => { cache.trust.insert(key.to_owned(), value); }
                    _ => { rows.entry(name.to_owned()).or_default().insert(key.to_owned(), crate::cache::StateVal::Present(value.into())); }
                }
            }
        }
        for (name, rows) in rows {
            cache.state.insert(name, crate::cache::Namespace::Loaded { rows, revision: 1 });
        }
        let cache = Arc::new(std::sync::Mutex::new(cache));
        let mut seq = Seq::default();
        let (gc, gc_effects) = draft_gc::initial(&mut seq, now_ms(), STARTUP_COLLECT_DELAY_MS);
        let web = Rc::new(RefCell::new(Web { ls, sidecar, idb: Idb::Opening(Vec::new()), seq, state: WriteBehindState::Idle, gc, touched: HashMap::new(), cache: cache.clone() }));
        open_idb(&web);
        gc_run(&web, gc_effects.into_iter().collect());
        report.micros = (js_sys::Date::now() - start) * 1000.0;
        (Storage::from_parts(cache, Backend { web: Some(web) }), report)
    }
}

impl Backend {
    pub(crate) fn memory() -> Backend { Backend { web: None } }

    pub(crate) fn send(&self, cmd: Cmd) {
        match &self.web {
            Some(web) => handle(web, cmd),
            None => offline(cmd),
        }
    }

    pub(crate) fn flush(&self, _reason: FlushReason, _deadline: std::time::Duration) -> FlushReport {
        let Some(web) = self.web.as_ref().filter(|w| wb::has_pending(&w.borrow().state)) else { return FlushReport { clean: true, ..FlushReport::default() } };
        let rows = state_event(web, WriteBehindEvent::FlushRequested);
        // IndexedDB writes were issued as they came; the browser finishes them on its own.
        FlushReport { clean: false, rows, ..FlushReport::default() }
    }

    pub(crate) fn first_frame(&self, done: Option<crate::Loaded>) { if let Some(done) = done { done(); } }
    pub(crate) fn close(&self) -> FlushReport { self.flush(FlushReason::Quit, std::time::Duration::ZERO) }
    pub(crate) fn evictable_docs(&self) -> bool { self.web.as_ref().is_some_and(|w| matches!(w.borrow().idb, Idb::Open(_))) }
    pub(crate) fn evictable_state(&self) -> bool { self.web.as_ref().is_some_and(|w| w.borrow().ls.is_some()) }
    pub(crate) fn tracks_dirty_docs(&self) -> bool { self.web.as_ref().is_some_and(|w| !matches!(w.borrow().idb, Idb::Failed)) }
    pub(crate) fn tracks_dirty_state(&self) -> bool { self.evictable_state() }

    pub(crate) fn read_state_cold(&self, name: &str, key: &str) -> crate::ColdRead {
        let Some(web) = self.web.as_ref() else { return crate::ColdRead::Unavailable };
        let w = web.borrow();
        let Some(ls) = w.ls.as_ref() else { return crate::ColdRead::Unavailable };
        match ls.get_item(&[name, ":", key].concat()) {
            Ok(Some(v)) => crate::ColdRead::Present(Arc::from(v)),
            Ok(None) => crate::ColdRead::Absent,
            Err(_) => crate::ColdRead::Unavailable,
        }
    }

    pub(crate) fn shrink_memory(&self) {}
    pub(crate) fn sqlite_memory_bytes(&self) -> usize { 0 }
}

fn offline(cmd: Cmd) {
    match cmd {
        Cmd::PluginRecord { done: Some(done), .. } => done(Ok(())),
        Cmd::Outbox { op, done } => crate::outbox::offline(op, done),
        Cmd::LoadState { done: Some(done), .. } | Cmd::LoadDocs { done: Some(done), .. } | Cmd::LoadOutbox { done: Some(done) } => done(),
        Cmd::GetBlob { done, .. } => done(None),
        Cmd::GetPreview { done, .. } => done(None),
        Cmd::GetCache { done, .. } => done(None),
        Cmd::CommitSoon => {}
        _ => {}
    }
}

fn ls_set(web: &Rc<RefCell<Web>>, key: &str, value: Option<&str>) -> Result<(), String> {
    let w = web.borrow();
    let Some(ls) = &w.ls else { return Ok(()) };
    value.map_or_else(|| ls.remove_item(key), |v| ls.set_item(key, v)).map_err(|e| format!("{e:?}"))
}

fn handle(web: &Rc<RefCell<Web>>, cmd: Cmd) {
    match cmd {
        Cmd::State { name, key, value, seq } => {
            state_event(web, WriteBehindEvent::Set { key: (name, key), value: (value, seq) });
        }
        Cmd::ClearState { name } => {
            let n = name.clone();
            state_event(web, WriteBehindEvent::Drop(Box::new(move |k: &StateKey, _: &StateValue| k.0 == n)));
            let prefix = [name.as_str(), ":"].concat();
            let keys: Vec<String> = {
                let w = web.borrow();
                let Some(ls) = &w.ls else { return };
                (0..ls.length().unwrap_or(0)).filter_map(|i| ls.key(i).ok().flatten()).filter(|k| k.starts_with(&prefix)).collect()
            };
            for k in keys { ls_set(web, &k, None).ok(); }
        }
        Cmd::Window { id, frame } => {
            ls_set(web, &format!("{FRAMES}:{id}"), frame.map(|f| f.to_json().to_string()).as_deref()).ok();
        }
        Cmd::PluginRecord { id, record, done } => {
            let r = ls_set(web, &format!("{PLUGINS}:{id}"), record.enabled.map(|on| if on { "1" } else { "0" })).and_then(|()| ls_set(web, &format!("{TRUST}:{id}"), record.trusted.as_deref()));
            if let Some(done) = done { done(r.map_err(crate::StorageError)); }
        }
        // Every namespace was read at open; rehydrate any evicted lazy plugin rows from localStorage.
        Cmd::LoadState { names, done } => {
            use crate::cache::PostLoadGuard;
            let (ls, cache) = { let w = web.borrow(); (w.ls.clone(), w.cache.clone()) };
            let has_done = done.is_some();
            let mut pinned = Vec::new();
            {
                let mut c = lock_cache(&cache);
                for name in names {
                    c.loading_state.remove(&name);
                    let keys = c.evicted_state_keys(&name);
                    if keys.is_empty() {
                        if has_done && crate::is_lazy_plugin_namespace(&name) {
                            c.pin_state_load(&name, PostLoadGuard::None);
                            pinned.push(name);
                        }
                        continue;
                    }
                    if let Some(ls) = &ls {
                        rehydrate_keys(&mut c, ls, &name, keys);
                        if crate::is_lazy_plugin_namespace(&name) {
                            c.pin_state_load(&name, PostLoadGuard::JustLoaded);
                            pinned.push(name);
                        }
                    }
                }
            }
            if let Some(done) = done { done(); }
            if !pinned.is_empty() {
                let mut c = lock_cache(&cache);
                for name in &pinned { c.finish_state_load(name); }
            }
        }
        other => idb(web, other),
    }
}

/// Steps the state buffer; a batch is written to `localStorage` at once. Returns rows written.
fn state_event(web: &Rc<RefCell<Web>>, event: WriteBehindEvent<StateKey, StateValue>) -> usize {
    let effects: Vec<_> = {
        let mut w = web.borrow_mut();
        let Web { seq, state, .. } = &mut *w;
        wb::step(seq, state, event, STATE_MS).into_iter().collect()
    };
    let mut written = 0;
    for effect in effects {
        match effect {
            WriteBehindEffect::ArmTimer { attempt, delay_ms } => {
                let again = web.clone();
                later(delay_ms, move || { state_event(&again, WriteBehindEvent::TimerFired { attempt }); });
            }
            WriteBehindEffect::WriteBatch { attempt, batch } => {
                let result = write_state(web, &batch);
                if result.is_ok() {
                    let cache = web.borrow().cache.clone();
                    let mut guard = lock_cache(&cache);
                    for ((name, key), (_, seq)) in &batch { if *seq > 0 { guard.clear_state_dirty(name, key, *seq); } }
                }
                written += batch.len();
                let event = match result {
                    Ok(()) => WriteBehindEvent::WriteSucceeded { attempt },
                    Err(error) => WriteBehindEvent::WriteFailed { attempt, error },
                };
                written += state_event(web, event);
            }
            WriteBehindEffect::ReportError(e) => web_sys::console::warn_1(&format!("opencode-storage: state write failed, retrying: {e}").into()),
            WriteBehindEffect::CancelTimer | WriteBehindEffect::RejectClosed => {}
        }
    }
    written
}

fn write_state(web: &Rc<RefCell<Web>>, batch: &IndexMap<StateKey, StateValue>) -> Result<(), String> {
    for ((name, key), (value, _)) in batch {
        ls_set(web, &[name.as_str(), ":", key.as_str()].concat(), value.as_deref())?;
    }
    Ok(())
}

/// Runs `f` after `ms` on the page's event loop. A stale timer is fenced by its machine's attempt.
fn later(ms: u64, f: impl FnOnce() + 'static) {
    let Some(window) = web_sys::window() else { return };
    let callback = Closure::once(f);
    if window
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            callback.as_ref().unchecked_ref(),
            i32::try_from(ms).unwrap_or(i32::MAX),
        )
        .is_ok()
    {
        let _ = callback.into_js_value();
    }
}

pub(crate) fn on_success(req: &IdbRequest, f: impl FnOnce(JsValue) + 'static) {
    let target = req.clone();
    let callback = Closure::once_into_js(move || f(target.result().unwrap_or(JsValue::UNDEFINED)));
    req.set_onsuccess(Some(callback.unchecked_ref()));
}

fn open_idb(web: &Rc<RefCell<Web>>) {
    let opening = web_sys::window().and_then(|w| w.indexed_db().ok().flatten()).and_then(|factory| factory.open_with_u32(DB, 1).ok());
    let Some(req) = opening else {
        web.borrow_mut().idb = Idb::Failed;
        return;
    };
    let upgrade = req.clone();
    let on_upgrade = Closure::once_into_js(move || {
        let Ok(db) = upgrade.result().and_then(|r| r.dyn_into::<IdbDatabase>()) else { return };
        for store in STORES {
            if !db.object_store_names().contains(store) {
                db.create_object_store(store).ok();
            }
        }
    });
    req.set_onupgradeneeded(Some(on_upgrade.unchecked_ref()));
    let failed = web.clone();
    let on_error = Closure::once_into_js(move || {
        let queued = std::mem::replace(&mut failed.borrow_mut().idb, Idb::Failed);
        if let Idb::Opening(cmds) = queued { cmds.into_iter().for_each(offline); }
    });
    req.set_onerror(Some(on_error.unchecked_ref()));
    let opened = web.clone();
    on_success(&req, move |result| {
        let Ok(db) = result.dyn_into::<IdbDatabase>() else { return };
        let queued = std::mem::replace(&mut opened.borrow_mut().idb, Idb::Open(db));
        index_documents(&opened);
        if let Idb::Opening(cmds) = queued { cmds.into_iter().for_each(|cmd| idb(&opened, cmd)); }
    });
}

/// The document keys, so a lookup of one that isn't stored answers at once.
fn index_documents(web: &Rc<RefCell<Web>>) {
    let Some(store) = store(web, "documents", IdbTransactionMode::Readonly) else { return };
    let Ok(req) = store.get_all_keys() else { return };
    let cache = web.borrow().cache.clone();
    on_success(&req, move |keys| {
        let mut c = lock_cache(&cache);
        for k in js_sys::Array::from(&keys).iter().filter_map(|k| k.as_string()) {
            c.docs.entry(k).or_insert(Doc::Stored);
        }
        c.docs_index = DocsIndex::Ready;
    });
}

fn lock_cache(cache: &Arc<std::sync::Mutex<crate::cache::Cache>>) -> std::sync::MutexGuard<'_, crate::cache::Cache> {
    cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn pack_tagged(tag: i64, data: &[u8]) -> JsValue {
    let mut b = tag.to_le_bytes().to_vec();
    b.extend_from_slice(data);
    JsValue::from(js_sys::Uint8Array::from(&b[..]))
}

fn unpack_tagged(v: &JsValue) -> Option<(i64, Vec<u8>)> {
    let b = bytes(v)?;
    if b.len() < 8 { return None; }
    Some((i64::from_le_bytes(b[..8].try_into().unwrap_or([0; 8])), b[8..].to_vec()))
}

fn store(web: &Rc<RefCell<Web>>, name: &str, mode: IdbTransactionMode) -> Option<web_sys::IdbObjectStore> {
    let w = web.borrow();
    let Idb::Open(db) = &w.idb else { return None };
    db.transaction_with_str_and_mode(name, mode).ok()?.object_store(name).ok()
}

fn put(web: &Rc<RefCell<Web>>, name: &str, key: &str, value: Option<&JsValue>, done: Option<crate::Done>) {
    let tx = {
        let w = web.borrow();
        let Idb::Open(db) = &w.idb else {
            if let Some(done) = done { done(Err(crate::StorageError("IndexedDB is unavailable".into()))); }
            return;
        };
        db.transaction_with_str_and_mode(name, IdbTransactionMode::Readwrite).ok()
    };
    let started = tx.as_ref().and_then(|tx| {
        let s = tx.object_store(name).ok()?;
        let req = match value {
            Some(v) => s.put_with_key(v, &JsValue::from_str(key)).ok()?,
            None => s.delete(&JsValue::from_str(key)).ok()?,
        };
        Some((tx, req))
    });
    match (started, done) {
        (Some((tx, _req)), Some(done)) => {
            let slot = Rc::new(RefCell::new(Some(done)));
            let finish = |slot: Rc<RefCell<Option<crate::Done>>>, res: Result<(), crate::StorageError>| {
                Closure::once_into_js(move || {
                    if let Some(done) = slot.borrow_mut().take() { done(res); }
                })
            };
            let on_complete = finish(slot.clone(), Ok(()));
            let on_error = finish(slot.clone(), Err(crate::StorageError(format!("IndexedDB {name} write failed"))));
            let on_abort = finish(slot, Err(crate::StorageError(format!("IndexedDB {name} write aborted"))));
            tx.set_oncomplete(Some(on_complete.unchecked_ref()));
            tx.set_onerror(Some(on_error.unchecked_ref()));
            tx.set_onabort(Some(on_abort.unchecked_ref()));
        }
        (None, Some(done)) => done(Err(crate::StorageError("IndexedDB is unavailable".into()))),
        _ => {}
    }
}

fn get(web: &Rc<RefCell<Web>>, name: &str, key: &str, f: impl FnOnce(JsValue) + 'static) {
    let tx = {
        let w = web.borrow();
        let Idb::Open(db) = &w.idb else {
            f(JsValue::UNDEFINED);
            return;
        };
        db.transaction_with_str_and_mode(name, IdbTransactionMode::Readonly).ok()
    };
    let req = tx
        .as_ref()
        .and_then(|tx| tx.object_store(name).ok())
        .and_then(|s| s.get(&JsValue::from_str(key)).ok());
    let (Some(tx), Some(req)) = (tx, req) else {
        f(JsValue::UNDEFINED);
        return;
    };
    type GetState = (Option<Box<dyn FnOnce(JsValue)>>, Vec<Closure<dyn FnMut(JsValue)>>);
    let state: Rc<RefCell<GetState>> = Rc::new(RefCell::new((Some(Box::new(f)), Vec::with_capacity(4))));
    let make_cb = |req: IdbRequest, tx: IdbTransaction, state: Rc<RefCell<GetState>>, read_result: bool| {
        Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            req.set_onsuccess(None);
            req.set_onerror(None);
            tx.set_onerror(None);
            tx.set_onabort(None);
            let val = if read_result { req.result().unwrap_or(JsValue::UNDEFINED) } else { JsValue::UNDEFINED };
            let (cb, closures) = {
                let mut guard = state.borrow_mut();
                (guard.0.take(), std::mem::take(&mut guard.1))
            };
            if let Some(cb) = cb {
                cb(val);
            }
            // Defer dropping the currently-executing `Closure` to the next turn so `&mut dyn FnMut`
            // is never freed while live on the call stack, while guaranteeing zero leaked closures.
            if !closures.is_empty() {
                later(0, move || drop(closures));
            }
        })
    };
    let on_ok = make_cb(req.clone(), tx.clone(), state.clone(), true);
    let on_err = make_cb(req.clone(), tx.clone(), state.clone(), false);
    let on_tx_err = make_cb(req.clone(), tx.clone(), state.clone(), false);
    let on_abort = make_cb(req.clone(), tx.clone(), state.clone(), false);
    req.set_onsuccess(Some(on_ok.as_ref().unchecked_ref()));
    req.set_onerror(Some(on_err.as_ref().unchecked_ref()));
    tx.set_onerror(Some(on_tx_err.as_ref().unchecked_ref()));
    tx.set_onabort(Some(on_abort.as_ref().unchecked_ref()));
    state.borrow_mut().1.extend([on_ok, on_err, on_tx_err, on_abort]);
}

pub(crate) fn bytes(v: &JsValue) -> Option<Vec<u8>> {
    v.dyn_ref::<js_sys::Uint8Array>().map(js_sys::Uint8Array::to_vec)
}

fn idb(web: &Rc<RefCell<Web>>, cmd: Cmd) {
    if let Idb::Opening(queue) = &mut web.borrow_mut().idb {
        queue.push(cmd);
        return;
    }
    if matches!(web.borrow().idb, Idb::Failed) {
        offline(cmd);
        return;
    }
    let now = now_ms();
    match cmd {
        Cmd::Doc { key, value, seq } => {
            let done = (seq > 0).then(|| -> crate::Done {
                let cache = web.borrow().cache.clone();
                let k = key.clone();
                Box::new(move |r| {
                    if r.is_ok() { lock_cache(&cache).clear_doc_dirty(&k, seq); }
                })
            });
            put(web, "documents", &key, value.map(|v| JsValue::from_str(&v)).as_ref(), done);
            gc_event(web, DraftGcEvent::DocumentsWritten { at_ms: now });
        }
        Cmd::Blob { id, data } => {
            put(web, "blobs", &id, Some(&js_sys::Uint8Array::from(&*data).into()), None);
            web.borrow_mut().touched.insert(id, now);
            gc_event(web, DraftGcEvent::BlobUploaded { at_ms: now });
        }
        Cmd::Outbox { op, done } => crate::outbox::web::handle(web, op, done),
        Cmd::Preview { server, session, value } => {
            let v = value.map(|(at, data)| pack_tagged(at, &data));
            let idb_key = preview_idb_key(web.borrow().sidecar.as_deref(), &server, &session);
            put(web, "previews", &idb_key, v.as_ref(), None);
        }
        Cmd::Cache { key, value } => {
            let v = value.map(|(version, data)| pack_tagged(version, &data));
            let idb_key = cache_idb_key(web.borrow().sidecar.as_deref(), &key);
            put(web, "caches", &idb_key, v.as_ref(), None);
        }
        Cmd::LoadDocs { keys, done } => {
            let left = Rc::new(RefCell::new((keys.len(), Vec::<String>::new(), done)));
            if keys.is_empty()
                && let Some(done) = left.borrow_mut().2.take()
            {
                done();
            }
            for key in keys {
                let (cache, left) = (web.borrow().cache.clone(), left.clone());
                let k = key.clone();
                get(web, "documents", &key, move |v| {
                    let mut pinned = false;
                    if let Some(text) = v.as_string() {
                        let mut c = lock_cache(&cache);
                        // Match native: only hydrate keys still in Doc::Stored so deletes cannot resurrect.
                        if matches!(c.docs.get(&k), Some(Doc::Stored)) {
                            c.pin_doc_load(&k);
                            c.docs.insert(k.clone(), Doc::Present(text.into()));
                            pinned = true;
                        }
                    }
                    let (finished_done, finished_pins) = {
                        let mut l = left.borrow_mut();
                        if pinned { l.1.push(k); }
                        l.0 -= 1;
                        if l.0 == 0 { (l.2.take(), std::mem::take(&mut l.1)) } else { (None, Vec::new()) }
                    };
                    if let Some(done) = finished_done { done(); }
                    if !finished_pins.is_empty() {
                        let mut c = lock_cache(&cache);
                        for key in &finished_pins { c.finish_doc_load(key); }
                    }
                });
            }
        }
        Cmd::LoadOutbox { done } => {
            let cache = web.borrow().cache.clone();
            let req = store(web, "outbox", IdbTransactionMode::Readonly).and_then(|s| s.get_all().ok());
            let finish = move |all: JsValue| {
                let mut rows: BTreeMap<String, Vec<OutboxRow>> = BTreeMap::new();
                for v in js_sys::Array::from(&all).iter().filter_map(|v| v.as_string()) {
                    if let Some(row) = outbox_from(&v) {
                        rows.entry(row.server.clone()).or_default().push(row);
                    }
                }
                rows.values_mut().for_each(|l| l.sort_by_key(|r| r.seq));
                let mut c = lock_cache(&cache);
                if matches!(c.outbox, OutboxCache::Unloaded) { c.outbox = OutboxCache::Loaded(rows); }
                drop(c);
                if let Some(done) = done { done(); }
            };
            match req {
                Some(req) => on_success(&req, finish),
                None => finish(JsValue::UNDEFINED),
            }
        }
        Cmd::GetBlob { id, done } => get(web, "blobs", &id, move |v| done(bytes(&v))),
        Cmd::GetPreview { server, session, done } => {
            let idb_key = preview_idb_key(web.borrow().sidecar.as_deref(), &server, &session);
            get(web, "previews", &idb_key, move |v| done(unpack_tagged(&v)));
        }
        Cmd::GetCache { key, min_version, max_version, done } => {
            let idb_key = cache_idb_key(web.borrow().sidecar.as_deref(), &key);
            get(web, "caches", &idb_key, move |v| {
                done(unpack_tagged(&v).filter(|(ver, _)| (min_version..=max_version).contains(ver)).map(|(_, data)| data))
            });
        }
        other => offline(other),
    }
}

pub(crate) fn outbox_json(row: &OutboxRow) -> String {
    serde_json::json!({
        "server": row.server, "id": row.id, "seq": row.seq, "session": row.session, "state": row.state,
        "operation_json": row.operation_json, "draft_json": row.draft_json, "prompt_json": row.prompt_json,
        "attachments": row.attachments, "paths_json": row.paths_json, "inbox": row.inbox, "why": row.why,
        "after_check": row.after_check, "restored": row.restored, "durable": row.durable, "legacy_json": row.legacy_json,
    })
    .to_string()
}

pub(crate) fn outbox_from(text: &str) -> Option<OutboxRow> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
    let opt = |k: &str| v[k].as_str().map(str::to_owned);
    let flag = |k: &str, default: bool| v[k].as_bool().unwrap_or(default);
    Some(OutboxRow {
        server: s("server"), id: s("id"), seq: v["seq"].as_i64().unwrap_or(0), session: s("session"), state: s("state"),
        operation_json: s("operation_json"), draft_json: s("draft_json"), prompt_json: opt("prompt_json"),
        attachments: serde_json::from_value(v["attachments"].clone()).unwrap_or_default(), paths_json: s("paths_json"),
        inbox: flag("inbox", false), why: s("why"), after_check: opt("after_check"), restored: flag("restored", false),
        durable: flag("durable", true), legacy_json: opt("legacy_json"),
    })
}

fn gc_event(web: &Rc<RefCell<Web>>, event: DraftGcEvent) {
    let effects: Vec<_> = {
        let mut w = web.borrow_mut();
        let Web { seq, gc, .. } = &mut *w;
        draft_gc::step(seq, gc, event).into_iter().collect()
    };
    gc_run(web, effects);
}

/// Carries out the blob sweep's effects. A sweep deletes the blobs no document or outbox row
/// mentions and this session hasn't touched within the grace period.
fn gc_run(web: &Rc<RefCell<Web>>, effects: Vec<DraftGcEffect>) {
    for effect in effects {
        match effect {
            DraftGcEffect::ArmTimer { attempt, delay_ms } => {
                let again = web.clone();
                later(u64::try_from(delay_ms).unwrap_or(0), move || gc_event(&again, DraftGcEvent::TimerFired { attempt, at_ms: now_ms() }));
            }
            DraftGcEffect::Collect { attempt, at_ms, before_ms } => collect(web, attempt, at_ms, before_ms),
            DraftGcEffect::ReportError(e) => web_sys::console::warn_1(&format!("opencode-storage: blob sweep failed: {e}").into()),
            DraftGcEffect::CancelTimer => {}
        }
    }
}

fn collect(web: &Rc<RefCell<Web>>, attempt: rune_core::machine::Attempt, at_ms: i64, before_ms: i64) {
    let reqs = (
        store(web, "documents", IdbTransactionMode::Readonly).and_then(|s| s.get_all().ok()),
        store(web, "outbox", IdbTransactionMode::Readonly).and_then(|s| s.get_all().ok()),
        store(web, "blobs", IdbTransactionMode::Readonly).and_then(|s| s.get_all_keys().ok()),
    );
    let (Some(docs), Some(outbox), Some(blobs)) = reqs else {
        gc_event(web, DraftGcEvent::CollectFailed { attempt, at_ms, error: "IndexedDB is unavailable".into() });
        return;
    };
    let text = Rc::new(RefCell::new(String::new()));
    for req in [&docs, &outbox] {
        let dst = text.clone();
        on_success(req, move |all| js_sys::Array::from(&all).iter().filter_map(|v| v.as_string()).for_each(|s| dst.borrow_mut().push_str(&s)));
    }
    let web = web.clone();
    // IndexedDB answers requests in the order they were made, so the keys come last.
    on_success(&blobs, move |keys| {
        let referenced = text.borrow();
        let (stale, oldest): (Vec<String>, Option<i64>) = {
            let w = web.borrow();
            let mut oldest: Option<i64> = None;
            let stale = js_sys::Array::from(&keys)
                .iter()
                .filter_map(|k| k.as_string())
                .filter(|id| !referenced.contains(id.as_str()))
                .filter(|id| match w.touched.get(id) {
                    Some(t) if *t >= before_ms => {
                        oldest = Some(oldest.map_or(*t, |o: i64| o.min(*t)));
                        false
                    }
                    _ => true,
                })
                .collect();
            (stale, oldest)
        };
        for id in &stale { put(&web, "blobs", id, None, None); }
        web.borrow_mut().touched.retain(|_, t| *t >= at_ms - BLOB_GRACE_MS);
        gc_event(&web, DraftGcEvent::CollectSucceeded { attempt, at_ms, oldest_orphan_ms: oldest });
    });
}

/// Browser store configuration captured via [`StorageConfig::app`].
pub struct StorageConfig {
    sidecar: Option<String>,
}

impl StorageConfig {
    /// The app's storage ([`crate::AppStorage`]): captures the active `sidecar` URL to qualify
    /// `"sidecar"` IndexedDB preview/cache keys; the native folders and import mean nothing here.
    pub fn app(app: crate::AppStorage) -> Option<StorageConfig> {
        Some(StorageConfig { sidecar: normalize_sidecar(app.sidecar.last().cloned()) })
    }
    /// The native open's packet hook: here the packet is ready at once.
    pub fn on_packet(self, _sent: fn()) -> StorageConfig { self }
    /// The native open's wait for the single-instance claim: one tab, nothing to wait for.
    pub fn after_claim(self) -> StorageConfig { self }

    /// The native open's early cache read; the browser keeps no cache rows yet, so nothing is
    /// offered.
    pub fn early_cache(self, _key: &'static str, _version: i64, _offer: impl FnOnce(&[u8]) + Send + 'static) -> StorageConfig { self }
}

/// The open, as the native backend stages it: here it's done at once (the state is read from
/// `localStorage` synchronously), so the boot packet and the storage are both ready.
pub struct Opening {
    boot: crate::BootPacket,
    ready: Option<(Storage, BootReport)>,
}

impl Opening {
    pub fn boot(&self) -> crate::BootPacket { self.boot.clone() }
    pub fn try_storage(&mut self) -> Option<(Storage, BootReport)> { self.ready.take() }
    pub fn proceed(&self) {}

    pub fn storage(mut self) -> (Storage, BootReport) {
        self.ready.take().unwrap_or_else(|| (Storage::memory(), BootReport { error: Some("the storage was taken already".into()), ..BootReport::default() }))
    }
}

impl Storage {
    /// [`Storage::open_web`], as an [`Opening`] whose packet is built from what it read.
    pub fn open_async(config: StorageConfig) -> Opening {
        let (storage, report) = Storage::open_web_with_sidecar(config.sidecar);
        let boot = crate::boot_packet::from_cache(&storage.cache());
        Opening { boot, ready: Some((storage, report)) }
    }
}

/// Desktop's databases aren't reachable from a browser.
pub fn desktop_recent_tabs(_dirs: &[std::path::PathBuf]) -> Option<(serde_json::Value, serde_json::Value)> { None }
