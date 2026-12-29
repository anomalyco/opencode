//! Evaluation helpers for small static host JS snippets (`@opencode/plugin`, `I18n` cache,
//! `Askpass` wrapper) inside a live PsychoScript [`HostCtx`].

#![forbid(unsafe_code)]

use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::psychoscript::CompiledModule;
#[cfg(not(target_arch = "wasm32"))]
use rune_psychoscript::psychoscript::Runtime;
use rune_psychoscript::{JsError, JsResult, JsVal};

/// One build-time precompiled host JS chunk: `(name, psbc_bytes)`.
pub type PrecompiledChunk = (&'static str, &'static [u8]);

#[cfg(not(target_arch = "wasm32"))]
type ChunkKey = (&'static str, usize, usize);
#[cfg(target_arch = "wasm32")]
type ChunkKey = &'static str;

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn chunk_key(name: &'static str, source: &'static str) -> ChunkKey {
    (name, source.as_ptr().addr(), source.len())
}

/// Sentinel `(name, 0, 0)` key for native `.psbc` chunks pre-decoded before a caller's `&'static`
/// source pointer/length is seen (valid `&str` pointers are always non-null). Promoted to the
/// caller's [`chunk_key`] on first [`compile`] hit.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn prewarmed_key(name: &'static str) -> ChunkKey {
    (name, 0, 0)
}

/// Cached compiled PsychoScript modules keyed by static chunk identity so host snippets are
/// parsed and compiled (or decoded from build-time `.psbc`) once while active (cleared at rest and
/// rebuilt on demand) with zero string allocations on lookup.
static COMPILED: Mutex<Vec<(ChunkKey, Arc<CompiledModule>)>> = Mutex::new(Vec::new());

fn lookup<V>(entries: &[(ChunkKey, V)], key: ChunkKey) -> Option<&V> {
    entries.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
}

fn upsert<V>(entries: &mut Vec<(ChunkKey, V)>, key: ChunkKey, val: V) -> Option<V> {
    if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| *k == key) {
        Some(std::mem::replace(slot, val))
    } else {
        entries.push((key, val));
        None
    }
}

/// Monotonic rest counter incremented while holding [`COMPILED`] inside [`clear_on_rest`].
/// Native off-thread prewarming snapshots this value before spawning and skips decoding or
/// inserting if a rest cycle began in the meantime.
#[cfg(not(target_arch = "wasm32"))]
static REST_GEN: AtomicU64 = AtomicU64::new(0);

/// Build-time precompiled host JS chunk tables registered at startup via [`register_precompiled`].
static REGISTERED: Mutex<Vec<&'static [PrecompiledChunk]>> = Mutex::new(Vec::new());

/// Lazily initialized compiler [`Runtime`] shared across static host JS chunks compiled from
/// source and dropped at rest alongside [`COMPILED`].
#[cfg(not(target_arch = "wasm32"))]
static COMPILER: Mutex<Option<Runtime>> = Mutex::new(None);

thread_local! {
    /// Whether this thread has registered [`clear_on_rest`] with Rune.
    static REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn clear_on_rest() {
    let drained = {
        let mut cache = COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(not(target_arch = "wasm32"))]
        REST_GEN.fetch_add(1, Ordering::AcqRel);
        std::mem::take(&mut *cache)
    };
    drop(drained);
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(mut compiler) = COMPILER.try_lock() {
        *compiler = None;
    }
    rune_psychoscript::psychoscript::trim_thread_caches();
}

fn ensure_rest_hook() {
    if REST_HOOK.try_with(|registered| !registered.replace(true)).unwrap_or(false) {
        rune::register_thread_rest_hook(clear_on_rest);
    }
}

/// Per-VM cache of evaluated static snippet exports so repeated `eval` / `eval_call` calls (e.g.
/// per-event `Askpass.Listen`) reuse the pinned factory instead of appending duplicate bytecode.
#[derive(Default)]
struct EvalCache(Vec<(ChunkKey, JsVal)>);

/// Approximate heap bytes retained by the process-wide `COMPILED` host-chunk cache and
/// `REGISTERED` table registry, deduplicating shared `CompiledModule` / `Arc<ModuleSource>` /
/// `Arc<ProtoMeta>` allocations against `seen_shared`.
pub fn estimated_bytes_dedup(seen_shared: &mut std::collections::HashSet<usize>) -> usize {
    let mut total = 0usize;
    if let Ok(cache) = COMPILED.try_lock() {
        total = total.saturating_add(
            cache
                .capacity()
                .saturating_mul(std::mem::size_of::<(ChunkKey, Arc<CompiledModule>)>()),
        );
        for (_, module) in cache.iter() {
            if seen_shared.insert(Arc::as_ptr(module).addr()) {
                total = total
                    .saturating_add(std::mem::size_of::<CompiledModule>())
                    .saturating_add(module.retained_bytes_dedup(seen_shared));
            }
        }
    }
    if let Ok(list) = REGISTERED.try_lock() {
        total = total.saturating_add(
            list.capacity().saturating_mul(std::mem::size_of::<&'static [PrecompiledChunk]>()),
        );
    }
    total
}

/// Approximate heap bytes retained by the process-wide `COMPILED` host-chunk cache.
pub fn estimated_bytes() -> usize {
    estimated_bytes_dedup(&mut std::collections::HashSet::new())
}

/// Registers a static table of build-time precompiled host JS chunks (produced by a host crate's
/// `build.rs` via `CompiledModule::to_bytes_stripped`) so [`compile`] and `compile_precompiled`
/// decode them directly via [`CompiledModule::from_bytes`] without runtime JS compilation.
///
/// On `wasm32`, the host crate must register both its own host chunks and
/// `opencode-plugin-runtime`'s static host chunks before creating any plugin VM.
pub fn register_precompiled(chunks: &'static [PrecompiledChunk]) {
    if chunks.is_empty() {
        return;
    }
    {
        let mut list = REGISTERED.lock().unwrap_or_else(PoisonError::into_inner);
        if !list
            .iter()
            .any(|existing| std::ptr::eq(existing.as_ptr(), chunks.as_ptr()) && existing.len() == chunks.len())
        {
            list.push(chunks);
        }
    }
    ensure_rest_hook();
}

fn find_precompiled(name: &str) -> Option<&'static [u8]> {
    let list = REGISTERED.lock().unwrap_or_else(PoisonError::into_inner);
    for table in list.iter() {
        if let Some(&(_, bytes)) = table.iter().find(|&&(n, _)| n == name) {
            return Some(bytes);
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn compile_from_source(name: &'static str, source: &'static str) -> JsResult<Arc<CompiledModule>> {
    let rt = COMPILER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(Runtime::make)
        .clone();
    ensure_rest_hook();
    let compiled = rt.compile_module(source, name).map(Arc::new).map_err(JsError::from);
    rune_psychoscript::psychoscript::trim_thread_caches();
    compiled
}

fn decode_precompiled(name: &'static str, bytes: &'static [u8]) -> JsResult<Arc<CompiledModule>> {
    CompiledModule::from_bytes(bytes)
        .map(Arc::new)
        .map_err(|err| JsError::runtime(format!("{name}: invalid precompiled host chunk: {err}")))
}

fn eval_module(ctx: &mut HostCtx<'_>, key: ChunkKey, module: &CompiledModule) -> JsResult<Val> {
    let val = ctx
        .eval_compiled(module)
        .map_err(|err| JsError::runtime(ctx.format_val(err)))?;
    if let Some(pin) = JsVal::pin(ctx, val) {
        ctx.with_user_data_or_default::<EvalCache, _>(|c| {
            if c.0.len() >= 128 {
                c.0.clear();
            }
            upsert(&mut c.0, key, pin);
        });
    }
    Ok(val)
}

/// Decodes a build-time precompiled host JS chunk by static `name` on `wasm32` without referencing
/// raw JS source text in `.rodata`.
#[cfg(target_arch = "wasm32")]
pub fn compile_precompiled(name: &'static str) -> JsResult<Arc<CompiledModule>> {
    {
        let cache = COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hit) = lookup(&cache, name) {
            return Ok(hit.clone());
        }
    }
    let bytes = find_precompiled(name).ok_or_else(|| {
        JsError::runtime(format!(
            "{name}: runtime JS compilation is disabled on wasm32 (missing precompiled host chunk)"
        ))
    })?;
    let compiled = decode_precompiled(name, bytes)?;
    let mut cache = COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.len() >= 256 {
        cache.clear();
    }
    let replaced = upsert(&mut cache, name, compiled.clone());
    drop(cache);
    drop(replaced);
    ensure_rest_hook();
    Ok(compiled)
}

/// Evaluates a build-time precompiled host JS chunk by static `name` inside `ctx` on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn eval_precompiled(ctx: &mut HostCtx<'_>, name: &'static str) -> JsResult<Val> {
    let cached = ctx
        .with_user_data::<EvalCache, _>(|c| lookup(&c.0, name).cloned())
        .flatten();
    if let Some(hit) = cached {
        return Ok(hit.val(ctx));
    }
    let module = compile_precompiled(name)?;
    eval_module(ctx, name, &module)
}

/// Evaluates a build-time precompiled host JS factory chunk by static `name` and calls it with `args`.
#[cfg(target_arch = "wasm32")]
pub fn eval_call_precompiled(
    ctx: &mut HostCtx<'_>,
    name: &'static str,
    args: &[Val],
) -> JsResult<Val> {
    let factory = eval_precompiled(ctx, name)?;
    crate::js::call_fn_val(ctx, factory, Val::UNDEFINED, args)
}

/// Returns the current [`clear_on_rest`] generation for fencing off-thread [`prewarm_precompiled`]
/// batches so chunks decoded before a rest cycle are discarded instead of inserted afterward.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn rest_generation() -> u64 {
    REST_GEN.load(Ordering::Acquire)
}

/// Pre-decodes a registered build-time `.psbc` host JS chunk into `COMPILED` without knowing the
/// caller's `&'static str` source slice, so a later [`compile`], [`eval`], or [`eval_call`] call on
/// the UI thread promotes and reuses the cached module.
///
/// Returns `false` (dropping any decoded module outside `COMPILED` without inserting) when
/// [`clear_on_rest`] has advanced past `rest_gen`, signaling callers to abort the remaining batch.
/// Returns `true` otherwise (including when `name` is already cached, absent from `REGISTERED`, or
/// fails to decode, leaving the caller's path to surface any error).
#[cfg(not(target_arch = "wasm32"))]
pub fn prewarm_precompiled(name: &'static str, rest_gen: u64) -> bool {
    if REST_GEN.load(Ordering::Acquire) != rest_gen {
        return false;
    }
    {
        let cache = COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
        if REST_GEN.load(Ordering::Acquire) != rest_gen {
            return false;
        }
        if cache.iter().any(|((n, _, _), _)| *n == name) {
            return true;
        }
    }
    let Some(bytes) = find_precompiled(name) else {
        return true;
    };
    let Ok(compiled) = decode_precompiled(name, bytes) else {
        return true;
    };
    if REST_GEN.load(Ordering::Acquire) != rest_gen {
        return false;
    }
    let mut cache = COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
    if REST_GEN.load(Ordering::Acquire) != rest_gen {
        drop(cache);
        drop(compiled);
        return false;
    }
    let unused = if cache.iter().any(|((n, _, _), _)| *n == name) {
        Some(compiled)
    } else {
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.push((prewarmed_key(name), compiled));
        None
    };
    let inserted = unused.is_none();
    drop(cache);
    drop(unused);
    if inserted {
        ensure_rest_hook();
    }
    true
}

/// Compiles static JS `source` (or decodes its build-time `.psbc` bytecode) once per process into a
/// [`CompiledModule`] for `eval_compiled`.
#[cfg(not(target_arch = "wasm32"))]
pub fn compile(name: &'static str, source: &'static str) -> JsResult<Arc<CompiledModule>> {
    let key = chunk_key(name, source);
    let warmed_key = prewarmed_key(name);
    {
        let mut cache = COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hit) = lookup(&cache, key) {
            return Ok(hit.clone());
        }
        if let Some((slot_key, warmed)) = cache.iter_mut().find(|(k, _)| *k == warmed_key) {
            *slot_key = key;
            let warmed = warmed.clone();
            drop(cache);
            ensure_rest_hook();
            return Ok(warmed);
        }
    }
    let compiled = if let Some(bytes) = find_precompiled(name) {
        decode_precompiled(name, bytes)?
    } else {
        compile_from_source(name, source)?
    };
    let mut cache = COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.len() >= 256 {
        cache.clear();
    }
    let stale = cache.iter().position(|(k, _)| *k == warmed_key).map(|idx| cache.swap_remove(idx));
    let replaced = upsert(&mut cache, key, compiled.clone());
    drop(cache);
    drop(stale);
    drop(replaced);
    ensure_rest_hook();
    Ok(compiled)
}

/// Decodes the build-time `.psbc` host chunk for `name` on `wasm32`, dropping `_source` at inlining
/// time so raw host JS literals are omitted from `app_bg.wasm`.
#[cfg(target_arch = "wasm32")]
#[inline(always)]
pub fn compile(name: &'static str, _source: &'static str) -> JsResult<Arc<CompiledModule>> {
    compile_precompiled(name)
}

/// Evaluates static JS module snippet `source` (named `name` in stack traces) inside `ctx`,
/// reusing both the process-wide [`CompiledModule`] and the per-VM pinned result.
#[cfg(not(target_arch = "wasm32"))]
pub fn eval(ctx: &mut HostCtx<'_>, name: &'static str, source: &'static str) -> JsResult<Val> {
    let key = chunk_key(name, source);
    let cached = ctx
        .with_user_data::<EvalCache, _>(|c| lookup(&c.0, key).cloned())
        .flatten();
    if let Some(hit) = cached {
        return Ok(hit.val(ctx));
    }
    let module = compile(name, source)?;
    eval_module(ctx, key, &module)
}

/// Evaluates the build-time `.psbc` host chunk for `name` on `wasm32`, dropping `_source` at
/// inlining time so raw host JS literals are omitted from `app_bg.wasm`.
#[cfg(target_arch = "wasm32")]
#[inline(always)]
pub fn eval(ctx: &mut HostCtx<'_>, name: &'static str, _source: &'static str) -> JsResult<Val> {
    eval_precompiled(ctx, name)
}

/// Evaluates a static JS factory snippet `source` (returning a function) and immediately calls it with `args`.
#[cfg(not(target_arch = "wasm32"))]
pub fn eval_call(
    ctx: &mut HostCtx<'_>,
    name: &'static str,
    source: &'static str,
    args: &[Val],
) -> JsResult<Val> {
    let factory = eval(ctx, name, source)?;
    crate::js::call_fn_val(ctx, factory, Val::UNDEFINED, args)
}

/// Evaluates the build-time `.psbc` host factory chunk for `name` and calls it with `args` on
/// `wasm32`, dropping `_source` at inlining time so raw host JS literals are omitted from `.rodata`.
#[cfg(target_arch = "wasm32")]
#[inline(always)]
pub fn eval_call(
    ctx: &mut HostCtx<'_>,
    name: &'static str,
    _source: &'static str,
    args: &[Val],
) -> JsResult<Val> {
    eval_call_precompiled(ctx, name, args)
}
