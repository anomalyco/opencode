//! Explicit `PackState` fetch state machine, `import.meta.url`-anchored browser fetch with
//! 30 s `AbortController` timeout and 4 MiB byte cap, FNV-1a digest verification, and
//! bounds-checked `PSBP` v1 decoding.

use std::cell::RefCell;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

use super::{MAX_PACK_BYTES, MAX_PACK_MODULES, PackModules};
use crate::App;
use crate::plugin_host::Origin;

/// Per-fetch timeout for `plugins/<id>.psbcpack` (30 s).
const FETCH_TIMEOUT_MS: u32 = 30_000;
const PSBP_MAGIC: &[u8; 4] = b"PSBP";
const PSBP_VERSION: u32 = 1;
const FNV1A_64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_64_PRIME: u64 = 0x0100_0000_01b3;

type Waiter = Box<dyn FnOnce(Result<PackModules, String>)>;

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
                *self = PackState::Loading { attempt, waiters: waiter.into_iter().collect() };
                effects.start_fetch = Some(attempt);
            }
            (PackState::Failed(_), PackEvent::Ensure { waiter, allow_retry: true }) => {
                let attempt = next_id(next_attempt);
                *self = PackState::Loading { attempt, waiters: waiter.into_iter().collect() };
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
    let base = modules.len().saturating_mul(std::mem::size_of::<(Box<str>, Box<[u8]>)>());
    modules.iter().fold(base, |acc, (p, b)| acc.saturating_add(p.len()).saturating_add(b.len()))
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

#[wasm_bindgen(inline_js = r#"
export function fetchPsbcPack(relPath, hash16, baseUrl, maxBytes, timeoutMs, onDone) {
  (async () => {
    let query = `h=${encodeURIComponent(hash16)}`;
    if (typeof document !== 'undefined') {
      try {
        const raw = document.getElementById('page')?.textContent;
        const build = raw ? JSON.parse(raw)?.build : null;
        if (typeof build === 'string' && /^[A-Za-z0-9_-]+$/.test(build)) {
          query = `v=${encodeURIComponent(build)}`;
        }
      } catch {}
    }
    const base = baseUrl || (typeof document !== 'undefined' ? document.baseURI : '');
    const resolved = new URL(`${relPath}?${query}`, base).href;
    const ac = typeof AbortController === 'function' ? new AbortController() : null;
    const timer = ac ? setTimeout(() => ac.abort(), timeoutMs) : 0;
    try {
      const init = ac ? { credentials: 'same-origin', redirect: 'manual', signal: ac.signal } : { credentials: 'same-origin', redirect: 'manual' };
      const r = await fetch(resolved, init);
      if (r.type === 'opaqueredirect' || !r.ok) {
        await r.body?.cancel().catch(() => {});
        throw new Error(`${relPath}: HTTP ${r.status || 302}`);
      }
      const ct = (r.headers.get('content-type') || '').toLowerCase();
      if (ct.includes('text/html')) {
        await r.body?.cancel().catch(() => {});
        throw new Error(`${relPath}: unexpected content-type ${ct}`);
      }
      const rawCl = r.headers.get('content-length');
      if (
        rawCl !== null &&
        rawCl.split(',').some(part => {
          const n = Number(part.trim());
          return Number.isFinite(n) && n > maxBytes;
        })
      ) {
        await r.body?.cancel().catch(() => {});
        throw new Error(`${relPath}: content-length exceeds ${maxBytes} bytes`);
      }
      if (!r.body) {
        const buf = await r.arrayBuffer();
        if (buf.byteLength > maxBytes) {
          throw new Error(`${relPath}: body exceeds ${maxBytes} bytes`);
        }
        return new Uint8Array(buf);
      }
      const reader = r.body.getReader();
      const chunks = [];
      let total = 0;
      try {
        for (;;) {
          const { done, value } = await reader.read();
          if (done) break;
          if (!value || value.byteLength === 0) continue;
          total += value.byteLength;
          if (total > maxBytes) {
            await reader.cancel().catch(() => {});
            throw new Error(`${relPath}: body exceeds ${maxBytes} bytes`);
          }
          chunks.push(value);
        }
      } finally {
        reader.releaseLock();
      }
      const out = new Uint8Array(total);
      let at = 0;
      for (const chunk of chunks) {
        out.set(chunk, at);
        at += chunk.byteLength;
      }
      return out;
    } catch (err) {
      if (ac && ac.signal.aborted) {
        throw new Error(`${relPath}: timed out after ${timeoutMs}ms`);
      }
      throw err;
    } finally {
      if (timer) clearTimeout(timer);
    }
  })().then(
    bytes => onDone(true, bytes),
    err => onDone(false, err instanceof Error ? err.message : String(err)),
  );
}
"#)]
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

pub(crate) fn has_pack(id: &str) -> bool {
    super::super::sources::psbc_pack_hash(id).is_some()
}

pub(in crate::plugin_host::runtime) fn get_loaded(id: &str) -> Option<PackModules> {
    STORE.with(|cell| {
        let store = cell.borrow();
        match store.packs.get(id) {
            Some(PackState::Loaded { modules, .. }) => Some(Arc::clone(modules)),
            _ => None,
        }
    })
}

pub(in crate::plugin_host::runtime) fn is_unloaded(id: &str) -> bool {
    STORE.with(|cell| {
        let store = cell.borrow();
        matches!(store.packs.get(id), None | Some(PackState::Unloaded))
    })
}

pub(in crate::plugin_host::runtime) fn is_loading(id: &str) -> bool {
    STORE.with(|cell| {
        let store = cell.borrow();
        matches!(store.packs.get(id), Some(PackState::Loading { .. }))
    })
}

pub(in crate::plugin_host::runtime) fn in_flight_count() -> usize {
    STORE.with(|cell| {
        let store = cell.borrow();
        store.packs.values().filter(|s| matches!(s, PackState::Loading { .. })).count()
    })
}

#[cfg(feature = "perf-monitor")]
pub(in crate::plugin_host::runtime) fn estimated_bytes() -> usize {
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
pub(in crate::plugin_host::runtime) fn needs_pack(app: &App, i: usize) -> bool {
    let p = &app.plugins.list[i];
    matches!(p.origin, Origin::Embedded { psbc, .. } if psbc.is_empty())
        && has_pack(&p.manifest.id)
        && get_loaded(&p.manifest.id).is_none()
}

/// Starts fetching `id`'s `.psbcpack` when `Unloaded` (never retrying failures automatically) and
/// notifies `waker` once the fetch settles.
pub(in crate::plugin_host::runtime) fn prefetch(id: &str, waker: Option<rune::Waker>) {
    let Some(expected_hash) = super::super::sources::psbc_pack_hash(id) else { return };
    if get_loaded(id).is_some() {
        return;
    }
    let waiter: Option<Waiter> = waker.map(|w| Box::new(move |_| w()) as Waiter);
    dispatch_ensure(id, expected_hash, waiter, false);
}

/// Ensures `id`'s `.psbcpack` is loaded (allowing explicit retry after `Failed`). Returns
/// `Some(modules)` immediately when already loaded; otherwise runs `on_done` when the fetch
/// completes, deduplicating concurrent callers for the same `id`.
pub(crate) fn ensure_loaded(
    id: &str,
    on_done: impl FnOnce(Result<PackModules, String>) + 'static,
) -> Option<PackModules> {
    if let Some(modules) = get_loaded(id) {
        return Some(modules);
    }
    let Some(expected_hash) = super::super::sources::psbc_pack_hash(id) else {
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
                    let len = arr.byte_length();
                    if len > MAX_PACK_BYTES {
                        Err(format!("plugin bytecode pack exceeds {MAX_PACK_BYTES} bytes"))
                    } else {
                        let mut bytes = vec![0u8; len as usize];
                        arr.copy_to(&mut bytes);
                        decode_pack(&bytes, expected_hash)
                    }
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
    if bytes.len() > MAX_PACK_BYTES as usize {
        return Err(format!("plugin bytecode pack exceeds {MAX_PACK_BYTES} bytes"));
    }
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