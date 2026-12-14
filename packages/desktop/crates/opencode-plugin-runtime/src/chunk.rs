//! Evaluation helpers for small static host JS snippets (`@opencode/plugin`, `I18n` cache,
//! `Askpass` wrapper) inside a live PsychoScript [`HostCtx`].

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::psychoscript::CompiledModule;
#[cfg(not(target_arch = "wasm32"))]
use rune_psychoscript::psychoscript::Runtime;
use rune_psychoscript::{JsError, JsResult, JsVal};

mod precompiled {
    include!(concat!(env!("OUT_DIR"), "/host_chunks.rs"));
}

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

/// Cached compiled PsychoScript modules keyed by static chunk identity so host snippets are
/// parsed and compiled (or decoded from build-time `.psbc`) once per process with zero string
/// allocations on lookup.
static COMPILED: Mutex<BTreeMap<ChunkKey, Arc<CompiledModule>>> = Mutex::new(BTreeMap::new());

/// Extra host-crate precompiled chunk tables registered at startup via [`register_precompiled`].
static REGISTERED: Mutex<Vec<&'static [PrecompiledChunk]>> = Mutex::new(Vec::new());

/// Per-VM cache of evaluated static snippet exports so repeated `eval` / `eval_call` calls (e.g.
/// per-event `Askpass.Listen`) reuse the pinned factory instead of appending duplicate bytecode.
#[derive(Default)]
struct EvalCache(HashMap<ChunkKey, JsVal>);

/// Approximate heap bytes retained by the process-wide `COMPILED` host-chunk cache and
/// `REGISTERED` table registry, deduplicating shared `CompiledModule` / `Arc<ModuleSource>` /
/// `Arc<ProtoMeta>` allocations against `seen_shared`.
pub fn estimated_bytes_dedup(seen_shared: &mut std::collections::HashSet<usize>) -> usize {
    let mut total = 0usize;
    if let Ok(cache) = COMPILED.try_lock() {
        total = total.saturating_add(
            cache
                .len()
                .saturating_mul(std::mem::size_of::<(ChunkKey, Arc<CompiledModule>)>().saturating_mul(2)),
        );
        for module in cache.values() {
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
/// `build.rs` via `CompiledModule::to_bytes_stripped`) so [`compile`] decodes them directly via
/// [`CompiledModule::from_bytes`] without runtime JS compilation.
pub fn register_precompiled(chunks: &'static [PrecompiledChunk]) {
    if chunks.is_empty() {
        return;
    }
    let mut list = REGISTERED.lock().unwrap_or_else(PoisonError::into_inner);
    if !list
        .iter()
        .any(|existing| std::ptr::eq(existing.as_ptr(), chunks.as_ptr()) && existing.len() == chunks.len())
    {
        list.push(chunks);
    }
}

fn find_precompiled(name: &str) -> Option<&'static [u8]> {
    if let Some(&(_, bytes)) = precompiled::CHUNKS.iter().find(|&&(n, _)| n == name) {
        return Some(bytes);
    }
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
    Runtime::make()
        .compile_module(source, name)
        .map(Arc::new)
        .map_err(JsError::from)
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
            c.0.insert(key, pin);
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
        if let Some(hit) = cache.get(&name) {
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
    cache.insert(name, compiled.clone());
    Ok(compiled)
}

/// Evaluates a build-time precompiled host JS chunk by static `name` inside `ctx` on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn eval_precompiled(ctx: &mut HostCtx<'_>, name: &'static str) -> JsResult<Val> {
    let cached = ctx
        .with_user_data::<EvalCache, _>(|c| c.0.get(&name).cloned())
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

/// Compiles static JS `source` (or decodes its build-time `.psbc` bytecode) once per process into a
/// [`CompiledModule`] for `eval_compiled`.
#[cfg(not(target_arch = "wasm32"))]
pub fn compile(name: &'static str, source: &'static str) -> JsResult<Arc<CompiledModule>> {
    let key = chunk_key(name, source);
    {
        let cache = COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hit) = cache.get(&key) {
            return Ok(hit.clone());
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
    cache.insert(key, compiled.clone());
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
        .with_user_data::<EvalCache, _>(|c| c.0.get(&key).cloned())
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
