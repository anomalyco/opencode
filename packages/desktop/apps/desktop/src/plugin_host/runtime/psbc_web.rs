//! Lazy `wasm32` loader for externalized built-in plugin `.psbcpack` bytecode bundles,
//! hash-verified pre-baked English dormant records, and cold-wake action replay.
//!
//! Fetches `plugins/<id>.psbcpack` anchored to `app.js`'s `import.meta.url` (so subpath mounts and
//! deep `pushState` routes resolve beside the module), attaches `?v=<build>` read from
//! `<script id="page">` to stay aligned with `sw.js`'s build-pinned cache (falling back to
//! `?h=<hash16>` when no build stamp is present), enforces a 30 s `AbortController` timeout,
//! rejects non-OK or `text/html` responses, caps bodies at 4 MiB, verifies the 64-bit FNV-1a
//! digest emitted by `apps/desktop/build.rs`, and parses the `PSBP` v1 framing with strict bounds
//! checks.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use opencode_plugin_runtime::dormant::{Record, parse_records};
use rune::Tx;
use rune_psychoscript::Sources;
use rustc_hash::FxHashMap;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

use crate::App;
use crate::plugin_host::{Life, LifeEvent, Origin, bump, drive, stores};

/// Maximum accepted `.psbcpack` payload size (4 MiB).
const MAX_PACK_BYTES: u32 = 4 * 1024 * 1024;
/// Maximum module entries accepted from one `.psbcpack` archive.
const MAX_PACK_MODULES: usize = 1024;
/// Per-fetch timeout for `plugins/<id>.psbcpack` (30 s).
const FETCH_TIMEOUT_MS: u32 = 30_000;
const PSBP_MAGIC: &[u8; 4] = b"PSBP";
const PSBP_VERSION: u32 = 1;
const FNV1A_64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_64_PRIME: u64 = 0x0100_0000_01b3;

/// Pre-baked English `dormant::Record`s captured from the real `opencode-web` build for all
/// bundled web plugins. Entries are accepted only when `locale == "en"` and `record.hash` matches
/// `sources::embedded_hash(id)`; stale entries fall back to `PageLater` recording automatically.
const PREBAKED_EN: &str = include_str!("../../../assets/web-plugin-records-en.json");

/// Shared parsed `.psbc` module entries `(rel_path, psbc_bytes)` for one built-in web plugin.
pub(super) type PackModules = Arc<[(Box<str>, Box<[u8]>)]>;

type Waiter = Box<dyn FnOnce(Result<PackModules, String>)>;

/// Action triggered against a dormant or deferred plugin while its `.psbcpack` or store namespace
/// is still loading asynchronously; replayed once when `start_loaded` succeeds, or cleared if
/// superseded, disabled, or failed.
#[derive(Default)]
pub(crate) enum PendingWakeAction {
    #[default]
    None,
    Command {
        plugin: String,
        id: String,
        input: Option<String>,
    },
    MenuItem {
        plugin: String,
        key: String,
        target: String,
    },
    Callback {
        plugin: String,
        run: Box<dyn FnOnce(&mut App, &mut Tx)>,
    },
}

#[derive(Default)]
enum PackState {
    #[default]
    Unloaded,
    Loading {
        attempt: u64,
        waiters: Vec<Waiter>,
    },
    Loaded {
        modules: PackModules,
        bytes: usize,
    },
    Failed(String),
}

enum PackEvent {
    Ensure {
        waiter: Option<Waiter>,
        allow_retry: bool,
    },
    Arrived {
        attempt: u64,
        result: Result<PackModules, String>,
    },
}

struct PackEffects {
    start_fetch: Option<u64>,
    notify: Vec<(Waiter, Result<PackModules, String>)>,
}

impl PackState {
    fn step(&mut self, next_attempt: &mut u64, event: PackEvent) -> PackEffects {
        let mut effects = PackEffects { start_fetch: None, notify: Vec::new() };
        match (std::mem::take(self), event) {
            (PackState::Loaded { modules, bytes }, PackEvent::Ensure { waiter, .. }) => {
                if let Some(w) = waiter {
                    effects.notify.push((w, Ok(Arc::clone(&modules))));
                }
                *self = PackState::Loaded { modules, bytes };
            }
            (PackState::Loading { attempt, mut waiters }, PackEvent::Ensure { waiter, .. }) => {
                if let Some(w) = waiter {
                    waiters.push(w);
                }
                *self = PackState::Loading { attempt, waiters };
            }
            (PackState::Unloaded, PackEvent::Ensure { waiter, .. }) => {
                let attempt = next_id(next_attempt);
                let waiters = waiter.into_iter().collect();
                *self = PackState::Loading { attempt, waiters };
                effects.start_fetch = Some(attempt);
            }
            (PackState::Failed(_), PackEvent::Ensure { waiter, allow_retry: true }) => {
                let attempt = next_id(next_attempt);
                let waiters = waiter.into_iter().collect();
                *self = PackState::Loading { attempt, waiters };
                effects.start_fetch = Some(attempt);
            }
            (PackState::Failed(err), PackEvent::Ensure { waiter, allow_retry: false }) => {
                if let Some(w) = waiter {
                    effects.notify.push((w, Err(err.clone())));
                }
                *self = PackState::Failed(err);
            }
            (PackState::Loading { attempt: active, waiters }, PackEvent::Arrived { attempt, result })
                if active == attempt =>
            {
                for w in waiters {
                    effects.notify.push((w, result.clone()));
                }
                *self = match result {
                    Ok(modules) => {
                        let bytes = modules_bytes(&modules);
                        PackState::Loaded { modules, bytes }
                    }
                    Err(err) => PackState::Failed(err),
                };
            }
            (state, PackEvent::Arrived { .. }) => {
                *self = state;
            }
        }
        effects
    }
}

fn next_id(counter: &mut u64) -> u64 {
    *counter = counter.wrapping_add(1).max(1);
    *counter
}

fn modules_bytes(modules: &PackModules) -> usize {
    modules
        .iter()
        .fold(modules.len().saturating_mul(std::mem::size_of::<(Box<str>, Box<[u8]>)>()), |acc, (p, b)| {
            acc.saturating_add(p.len()).saturating_add(b.len())
        })
}

#[derive(Default)]
struct PackStore {
    packs: FxHashMap<String, PackState>,
    next_attempt: u64,
}

thread_local! {
    static STORE: RefCell<PackStore> = RefCell::default();
}

#[wasm_bindgen]
extern "C" {
    /// The URL of `app.js`, beside which `scripts/web.ps1` stages `plugins/*.psbcpack`.
    #[wasm_bindgen(thread_local_v2, js_namespace = ["import", "meta"], js_name = url)]
    static MODULE_URL: String;
}

#[wasm_bindgen(inline_js = "export function fetchPsbcPack(relPath, hash16, baseUrl, maxBytes, timeoutMs, onDone) {\n  (async () => {\n    let query = `h=${encodeURIComponent(hash16)}`;\n    if (typeof document !== 'undefined') {\n      try {\n        const raw = document.getElementById('page')?.textContent;\n        const build = raw ? JSON.parse(raw)?.build : null;\n        if (typeof build === 'string' && /^[A-Za-z0-9_-]+$/.test(build)) {\n          query = `v=${encodeURIComponent(build)}`;\n        }\n      } catch {}\n    }\n    const base = baseUrl || (typeof document !== 'undefined' ? document.baseURI : '');\n    const resolved = new URL(`${relPath}?${query}`, base).href;\n    const ac = typeof AbortController === 'function' ? new AbortController() : null;\n    const timer = ac ? setTimeout(() => ac.abort(), timeoutMs) : 0;\n    try {\n      const r = await fetch(resolved, ac ? { credentials: 'omit', signal: ac.signal } : { credentials: 'omit' });\n      if (!r.ok) {\n        await r.body?.cancel().catch(() => {});\n        throw new Error(`${relPath}: HTTP ${r.status}`);\n      }\n      const ct = (r.headers.get('content-type') || '').toLowerCase();\n      if (ct.includes('text/html')) {\n        await r.body?.cancel().catch(() => {});\n        throw new Error(`${relPath}: unexpected content-type ${ct}`);\n      }\n      const rawCl = r.headers.get('content-length');\n      if (rawCl !== null && rawCl.split(',').some(p => { const n = Number(p.trim()); return Number.isFinite(n) && n > maxBytes; })) {\n        await r.body?.cancel().catch(() => {});\n        throw new Error(`${relPath}: content-length exceeds ${maxBytes} bytes`);\n      }\n      if (!r.body) {\n        const buf = await r.arrayBuffer();\n        if (buf.byteLength > maxBytes) {\n          throw new Error(`${relPath}: body exceeds ${maxBytes} bytes`);\n        }\n        return new Uint8Array(buf);\n      }\n      const reader = r.body.getReader();\n      const chunks = [];\n      let total = 0;\n      try {\n        for (;;) {\n          const { done, value } = await reader.read();\n          if (done) break;\n          total += value.byteLength;\n          if (total > maxBytes) {\n            await reader.cancel().catch(() => {});\n            throw new Error(`${relPath}: body exceeds ${maxBytes} bytes`);\n          }\n          chunks.push(value);\n        }\n      } finally {\n        reader.releaseLock();\n      }\n      const out = new Uint8Array(total);\n      let at = 0;\n      for (const chunk of chunks) {\n        out.set(chunk, at);\n        at += chunk.byteLength;\n      }\n      return out;\n    } catch (err) {\n      if (ac && ac.signal.aborted) {\n        throw new Error(`${relPath}: timed out after ${timeoutMs}ms`);\n      }\n      throw err;\n    } finally {\n      if (timer) clearTimeout(timer);\n    }\n  })().then(\n    bytes => onDone(true, bytes),\n    err => onDone(false, err instanceof Error ? err.message : String(err)),\n  );\n}\n")]
extern "C" {
    #[wasm_bindgen(js_name = fetchPsbcPack)]
    fn fetch_psbc_pack(
        rel_path: &str,
        hash16: &str,
        base_url: &str,
        max_bytes: u32,
        timeout_ms: u32,
        on_done: &js_sys::Function,
    );
}

/// Seeds missing or stale bundled plugin entries from [`PREBAKED_EN`] when the active UI locale is
/// English and each entry's hash matches the compiled build's `HASHES` table. Leaves `found`
/// `None` if no stored records existed and nothing matched.
pub(super) fn seed_prebaked(mut found: Option<BTreeMap<String, Record>>) -> Option<BTreeMap<String, Record>> {
    if opencode_i18n::locale().id() != "en" {
        return found;
    }
    let prebaked = parse_records(PREBAKED_EN);
    if prebaked.is_empty() {
        return found;
    }
    for (id, rec) in prebaked {
        if rec.locale != "en" || super::sources::embedded_hash(&id) != Some(rec.hash.as_str()) {
            continue;
        }
        let needs_seed = found
            .as_ref()
            .and_then(|map| map.get(&id))
            .is_none_or(|cur| cur.hash != rec.hash || cur.locale != "en");
        if needs_seed {
            found.get_or_insert_with(BTreeMap::new).insert(id, rec);
        }
    }
    found
}

pub(super) fn has_pack(id: &str) -> bool {
    super::sources::psbc_pack_hash(id).is_some()
}

pub(super) fn get_loaded(id: &str) -> Option<PackModules> {
    STORE.with(|cell| {
        let store = cell.borrow();
        match store.packs.get(id) {
            Some(PackState::Loaded { modules, .. }) => Some(Arc::clone(modules)),
            _ => None,
        }
    })
}

pub(super) fn is_unloaded(id: &str) -> bool {
    STORE.with(|cell| {
        let store = cell.borrow();
        matches!(store.packs.get(id), None | Some(PackState::Unloaded))
    })
}

pub(super) fn is_loading(id: &str) -> bool {
    STORE.with(|cell| {
        let store = cell.borrow();
        matches!(store.packs.get(id), Some(PackState::Loading { .. }))
    })
}

pub(super) fn in_flight_count() -> usize {
    STORE.with(|cell| {
        let store = cell.borrow();
        store.packs.values().filter(|s| matches!(s, PackState::Loading { .. })).count()
    })
}

#[cfg(feature = "perf-monitor")]
pub(super) fn estimated_bytes() -> usize {
    STORE.with(|cell| {
        let Ok(store) = cell.try_borrow() else { return 0 };
        store.packs.iter().fold(0usize, |acc, (k, state)| {
            let extra = match state {
                PackState::Loaded { bytes, .. } => *bytes,
                PackState::Failed(msg) => msg.capacity(),
                PackState::Unloaded | PackState::Loading { .. } => 0,
            };
            acc.saturating_add(k.capacity()).saturating_add(extra)
        })
    })
}

/// Whether plugin `i` is an externalized embedded built-in whose `.psbcpack` is not yet loaded.
pub(super) fn needs_pack(app: &App, i: usize) -> bool {
    let p = &app.plugins.list[i];
    matches!(p.origin, Origin::Embedded { psbc, .. } if psbc.is_empty())
        && has_pack(&p.manifest.id)
        && get_loaded(&p.manifest.id).is_none()
}

/// Starts fetching `id`'s `.psbcpack` when `Unloaded` (never retrying failures automatically) and
/// notifies `waker` once the fetch settles.
pub(super) fn prefetch(id: &str, waker: Option<rune::Waker>) {
    let Some(expected_hash) = super::sources::psbc_pack_hash(id) else { return };
    if get_loaded(id).is_some() {
        return;
    }
    let waiter: Option<Waiter> = waker.map(|w| Box::new(move |_| w()) as Waiter);
    dispatch_ensure(id, expected_hash, waiter, false);
}

/// Ensures `id`'s `.psbcpack` is loaded (allowing explicit retry after `Failed`). Returns
/// `Some(modules)` immediately when already loaded; otherwise runs `on_done` when the fetch
/// completes, deduplicating concurrent callers for the same `id`.
pub(super) fn ensure_loaded(
    id: &str,
    on_done: impl FnOnce(Result<PackModules, String>) + 'static,
) -> Option<PackModules> {
    if let Some(modules) = get_loaded(id) {
        return Some(modules);
    }
    let Some(expected_hash) = super::sources::psbc_pack_hash(id) else {
        on_done(Err(format!("missing bytecode pack metadata for plugin `{id}`")));
        return None;
    };
    dispatch_ensure(id, expected_hash, Some(Box::new(on_done)), true);
    None
}

fn dispatch_ensure(id: &str, expected_hash: &'static str, waiter: Option<Waiter>, allow_retry: bool) {
    let effects = STORE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let store = &mut *guard;
        let state = store.packs.entry(id.to_owned()).or_default();
        state.step(&mut store.next_attempt, PackEvent::Ensure { waiter, allow_retry })
    });
    run_effects(id, expected_hash, effects);
}

fn run_effects(id: &str, expected_hash: &'static str, effects: PackEffects) {
    if let Some(attempt) = effects.start_fetch {
        spawn_fetch(id, expected_hash, attempt);
    }
    for (waiter, result) in effects.notify {
        waiter(result);
    }
}

fn spawn_fetch(id: &str, expected_hash: &'static str, attempt: u64) {
    let rel_path = format!("plugins/{id}.psbcpack");
    let base_url = MODULE_URL.with(String::clone);
    let id_owned = id.to_owned();
    let on_done = Closure::once_into_js(move |ok: bool, payload: JsValue| {
        let result = if ok {
            match payload.dyn_into::<js_sys::Uint8Array>() {
                Ok(arr) => {
                    let mut bytes = vec![0u8; arr.byte_length() as usize];
                    arr.copy_to(&mut bytes);
                    decode_pack(&bytes, expected_hash)
                }
                Err(_) => Err("unexpected plugin bytecode pack payload".to_owned()),
            }
        } else {
            Err(payload.as_string().unwrap_or_else(|| "plugin bytecode pack fetch failed".to_owned()))
        };
        let effects = STORE.with(|cell| {
            let mut guard = cell.borrow_mut();
            let store = &mut *guard;
            let state = store.packs.entry(id_owned.clone()).or_default();
            state.step(&mut store.next_attempt, PackEvent::Arrived { attempt, result })
        });
        run_effects(&id_owned, expected_hash, effects);
    });
    fetch_psbc_pack(
        &rel_path,
        expected_hash,
        &base_url,
        MAX_PACK_BYTES,
        FETCH_TIMEOUT_MS,
        on_done.unchecked_ref(),
    );
}

fn fnv1a_64_hex(bytes: &[u8]) -> String {
    let mut h = FNV1A_64_OFFSET;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(FNV1A_64_PRIME);
    }
    format!("{h:016x}")
}

fn take_slice<'a>(bytes: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], String> {
    let end = pos.checked_add(len).ok_or_else(|| "plugin bytecode pack length overflow".to_owned())?;
    let slice = bytes.get(*pos..end).ok_or_else(|| "truncated plugin bytecode pack".to_owned())?;
    *pos = end;
    Ok(slice)
}

fn take_u32(bytes: &[u8], pos: &mut usize) -> Result<u32, String> {
    let raw = take_slice(bytes, pos, 4)?;
    let arr: [u8; 4] = raw.try_into().map_err(|_| "truncated plugin bytecode pack".to_owned())?;
    Ok(u32::from_le_bytes(arr))
}

fn decode_pack(bytes: &[u8], expected_hash: &str) -> Result<PackModules, String> {
    let actual_hash = fnv1a_64_hex(bytes);
    if actual_hash != expected_hash {
        return Err(format!(
            "plugin bytecode pack hash mismatch (expected {expected_hash}, got {actual_hash})"
        ));
    }
    let mut pos = 0usize;
    let magic = take_slice(bytes, &mut pos, 4)?;
    if magic != PSBP_MAGIC {
        return Err("invalid plugin bytecode pack header".to_owned());
    }
    let version = take_u32(bytes, &mut pos)?;
    if version != PSBP_VERSION {
        return Err(format!("unsupported plugin bytecode pack version {version}"));
    }
    let count = usize::try_from(take_u32(bytes, &mut pos)?)
        .map_err(|_| "plugin bytecode pack module count overflow".to_owned())?;
    if count > MAX_PACK_MODULES {
        return Err(format!("plugin bytecode pack has too many modules ({count})"));
    }
    let mut modules: Vec<(Box<str>, Box<[u8]>)> = Vec::with_capacity(count);
    for _ in 0..count {
        let path_len = usize::try_from(take_u32(bytes, &mut pos)?)
            .map_err(|_| "plugin module path length overflow".to_owned())?;
        let path_raw = take_slice(bytes, &mut pos, path_len)?;
        let path = std::str::from_utf8(path_raw)
            .map_err(|_| "plugin module path is not valid UTF-8".to_owned())?;
        if path.is_empty() || path.starts_with(['/', '\\']) || path.contains("..") {
            return Err(format!("invalid plugin module path `{path}`"));
        }
        let psbc_len = usize::try_from(take_u32(bytes, &mut pos)?)
            .map_err(|_| "plugin module bytecode length overflow".to_owned())?;
        let psbc_raw = take_slice(bytes, &mut pos, psbc_len)?;
        modules.push((Box::from(path), Box::from(psbc_raw)));
    }
    if pos != bytes.len() {
        return Err("unexpected trailing bytes in plugin bytecode pack".to_owned());
    }
    Ok(modules.into_boxed_slice().into())
}

/// Clears any pending cold-wake action targeting `plugin`.
pub(super) fn clear_pending_for(app: &mut App, plugin: &str) {
    let matches = match &app.plugins.pending_wake {
        PendingWakeAction::None => false,
        PendingWakeAction::Command { plugin: p, .. }
        | PendingWakeAction::MenuItem { plugin: p, .. }
        | PendingWakeAction::Callback { plugin: p, .. } => p == plugin,
    };
    if matches {
        app.plugins.pending_wake = PendingWakeAction::None;
    }
}

/// Returns whether a pending cold-wake action is currently waiting on `plugin`.
pub(super) fn has_pending_for(app: &App, plugin: &str) -> bool {
    match &rune::Tracked::untracked(&app.plugins).pending_wake {
        PendingWakeAction::None => false,
        PendingWakeAction::Command { plugin: p, .. }
        | PendingWakeAction::MenuItem { plugin: p, .. }
        | PendingWakeAction::Callback { plugin: p, .. } => p == plugin,
    }
}

/// Queues `run` for one-shot replay if `plugin` is currently in `Life::Loading`.
pub(crate) fn queue_callback_if_loading(
    app: &mut App,
    plugin: &str,
    run: impl FnOnce(&mut App, &mut Tx) + 'static,
) -> bool {
    let loading = app
        .plugins
        .find(plugin)
        .is_some_and(|i| matches!(app.plugins.list[i].life, Life::Loading));
    if !loading {
        return false;
    }
    app.plugins.sleep_after_record.remove(plugin);
    app.plugins.pending_wake =
        PendingWakeAction::Callback { plugin: plugin.to_owned(), run: Box::new(run) };
    true
}

/// Resolves the dormant owner of command `id` before `wake_owners` clears its recorded contribs.
pub(crate) fn command_owner_before_wake(app: &App, id: &str) -> Option<String> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.listed().find_map(|(_, p)| {
        p.half
            .contribs
            .borrow()
            .commands
            .iter()
            .any(|c| c.key == id)
            .then(|| p.manifest.id.clone())
    })
}

/// Queues `id` for one-shot replay if its owning plugin is currently in `Life::Loading`.
pub(crate) fn queue_command_if_loading(
    app: &mut App,
    known_owner: Option<&str>,
    id: &str,
    input: Option<&str>,
) -> bool {
    let candidate = known_owner
        .or_else(|| id.split_once('.').map(|(owner, _)| owner))
        .map(str::to_owned);
    let Some(plugin) = candidate else { return false };
    let loading = app
        .plugins
        .find(&plugin)
        .is_some_and(|i| matches!(app.plugins.list[i].life, Life::Loading));
    if !loading {
        return false;
    }
    app.plugins.sleep_after_record.remove(&plugin);
    app.plugins.pending_wake = PendingWakeAction::Command {
        plugin,
        id: id.to_owned(),
        input: input.map(str::to_owned),
    };
    true
}

/// Resolves the dormant owner of menu item `key` before `wake_owners` clears its recorded contribs.
pub(crate) fn menu_owner_before_wake(app: &App, key: &str) -> Option<String> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.listed().find_map(|(_, p)| {
        p.half
            .contribs
            .borrow()
            .menu_items
            .iter()
            .any(|c| c.key == key)
            .then(|| p.manifest.id.clone())
    })
}

/// Queues menu item `key` for one-shot replay if its owning plugin is currently in `Life::Loading`
/// and owns `key` (either observed before wake or present in its cached dormant record).
pub(crate) fn queue_menu_item_if_loading(
    app: &mut App,
    known_owner: Option<&str>,
    key: &str,
    target: &str,
) -> bool {
    let plugin = match known_owner {
        Some(owner) => owner.to_owned(),
        None => {
            let Some((owner, _)) = key.split_once('.') else { return false };
            let in_record = app
                .plugins
                .dormant
                .records
                .get(owner)
                .is_some_and(|rec| {
                    rec.window
                        .get("menu_items")
                        .is_some_and(|items| items.iter().any(|e| e.key == key))
                });
            if !in_record {
                return false;
            }
            owner.to_owned()
        }
    };
    let loading = app
        .plugins
        .find(&plugin)
        .is_some_and(|i| matches!(app.plugins.list[i].life, Life::Loading));
    if !loading {
        return false;
    }
    app.plugins.sleep_after_record.remove(&plugin);
    app.plugins.pending_wake = PendingWakeAction::MenuItem {
        plugin,
        key: key.to_owned(),
        target: target.to_owned(),
    };
    true
}

/// Replays a queued command or menu item once after `plugin` finishes loading into `Life::Running`.
pub(super) fn replay_pending_for(app: &mut App, plugin: &str, tx: &mut Tx) {
    if !has_pending_for(app, plugin) {
        return;
    }
    match std::mem::take(&mut app.plugins.pending_wake) {
        PendingWakeAction::None => {}
        PendingWakeAction::Command { id, input, .. } => {
            let _ = crate::plugin_host::bridge::commands::run(app, &id, input.as_deref(), tx);
        }
        PendingWakeAction::MenuItem { key, target, .. } => {
            let _ = crate::plugin_host::bridge::commands::run_menu_item(app, &key, &target, tx);
        }
        PendingWakeAction::Callback { run, .. } => run(app, tx),
    }
}

/// Transitions `Life::Loading` plugin `i` into `Life::Errored` when its `.psbcpack` fetch fails.
pub(super) fn fail_pack_load(app: &mut App, i: usize, id: &str, err: String) {
    app.plugins.sleep_after_record.remove(id);
    clear_pending_for(app, id);
    let half = app.plugins.list[i].half.clone();
    let script = rune_psychoscript::Script::with_options(id, Sources::new(), super::vm::options(half));
    drive(app, i, LifeEvent::StartFailed(script, err));
}

/// Handles completion of either `stores::load` or `ensure_loaded` for `id`, starting the VM once
/// both store namespaces and `.psbcpack` bytecode are available.
pub(super) fn on_async_ready(
    app: &mut App,
    id: &str,
    pack_err: Option<String>,
    tx: &mut Tx,
    start_loaded: impl FnOnce(&mut App, usize),
) {
    let Some(i) = app.plugins.find(id).filter(|&i| matches!(app.plugins.list[i].life, Life::Loading)) else {
        return;
    };
    if app.plugins.disabled.contains(id) || super::lifecycle::sync::has_pending_teardown(id) {
        app.plugins.sleep_after_record.remove(id);
        clear_pending_for(app, id);
        app.plugins.list[i].life = Life::Disabled;
        crate::plugin_host::contrib::bump();
        bump();
        super::poll_state::mark_dirty(app);
    } else if !app.plugins.list[i].trust.allows() {
        app.plugins.sleep_after_record.remove(id);
        clear_pending_for(app, id);
        app.plugins.list[i].life = Life::AwaitingTrust;
        crate::plugin_host::contrib::bump();
        bump();
        super::poll_state::mark_dirty(app);
    } else if let Some(err) = pack_err {
        fail_pack_load(app, i, id, err);
    } else {
        let waiting_store =
            !app.plugins.list[i].manifest.stores.is_empty() && !stores::answers_for(id);
        if waiting_store || needs_pack(app, i) {
            return;
        }
        start_loaded(app, i);
        if app.plugins.list[i].running() {
            let had_pending = has_pending_for(app, id);
            if app.plugins.sleep_after_record.remove(id) && !had_pending {
                super::dormant_sweep::sleep_recorded(app, id);
                super::dormant::save(app);
            }
            if had_pending {
                replay_pending_for(app, id, tx);
            }
        } else {
            app.plugins.sleep_after_record.remove(id);
            clear_pending_for(app, id);
        }
    }
    rune::Tracked::touch(&app.plugins);
    tx.instant();
}