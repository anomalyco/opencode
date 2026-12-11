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

/// One build-time precompiled host JS chunk: `(name, source_fnv1a64, psbc_bytes)`.
pub type PrecompiledChunk = (&'static str, u64, &'static [u8]);

type ChunkKey = (&'static str, usize, usize);

#[inline]
fn chunk_key(name: &'static str, source: &'static str) -> ChunkKey {
    (name, source.as_ptr().addr(), source.len())
}

#[inline]
fn source_hash(source: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in source.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Cached compiled PsychoScript modules keyed by static `(name, source_ptr, source_len)` so static
/// host snippets are parsed and compiled (or decoded from build-time `.psbc`) once per process with
/// zero string allocations on lookup.
static COMPILED: Mutex<BTreeMap<ChunkKey, Arc<CompiledModule>>> = Mutex::new(BTreeMap::new());

/// Extra host-crate precompiled chunk tables registered at startup via [`register_precompiled`].
static REGISTERED: Mutex<Vec<&'static [PrecompiledChunk]>> = Mutex::new(Vec::new());

/// Per-VM cache of evaluated static snippet exports so repeated `eval` / `eval_call` calls (e.g.
/// per-event `Askpass.Listen`) reuse the pinned factory instead of appending duplicate bytecode.
#[derive(Default)]
struct EvalCache(HashMap<ChunkKey, JsVal>);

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

fn find_precompiled(name: &str, source: &str) -> Option<&'static [u8]> {
    let hash = source_hash(source);
    if let Some(&(_, _, bytes)) = precompiled::CHUNKS
        .iter()
        .find(|&&(n, h, _)| n == name && h == hash)
    {
        return Some(bytes);
    }
    let list = REGISTERED.lock().unwrap_or_else(PoisonError::into_inner);
    for table in list.iter() {
        if let Some(&(_, _, bytes)) = table.iter().find(|&&(n, h, _)| n == name && h == hash) {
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

#[cfg(target_arch = "wasm32")]
fn compile_from_source(name: &'static str, _source: &'static str) -> JsResult<Arc<CompiledModule>> {
    Err(JsError::runtime(format!(
        "{name}: runtime JS compilation is disabled on wasm32 (missing precompiled host chunk)"
    )))
}

/// Compiles static JS `source` (or decodes its build-time `.psbc` bytecode) once per process into a
/// [`CompiledModule`] for `eval_compiled`.
pub fn compile(name: &'static str, source: &'static str) -> JsResult<Arc<CompiledModule>> {
    let key = chunk_key(name, source);
    {
        let cache = COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hit) = cache.get(&key) {
            return Ok(hit.clone());
        }
    }
    let compiled = if let Some(bytes) = find_precompiled(name, source) {
        CompiledModule::from_bytes(bytes)
            .map(Arc::new)
            .map_err(|err| {
                JsError::runtime(format!("{name}: invalid precompiled host chunk: {err}"))
            })?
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

/// Evaluates static JS module snippet `source` (named `name` in stack traces) inside `ctx`,
/// reusing both the process-wide [`CompiledModule`] and the per-VM pinned result.
pub fn eval(ctx: &mut HostCtx<'_>, name: &'static str, source: &'static str) -> JsResult<Val> {
    let key = chunk_key(name, source);
    let cached = ctx
        .with_user_data::<EvalCache, _>(|c| c.0.get(&key).cloned())
        .flatten();
    if let Some(hit) = cached {
        return Ok(hit.val(ctx));
    }
    let module = compile(name, source)?;
    let val = ctx
        .eval_compiled(&module)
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

/// Evaluates a static JS factory snippet `source` (returning a function) and immediately calls it with `args`.
pub fn eval_call(
    ctx: &mut HostCtx<'_>,
    name: &'static str,
    source: &'static str,
    args: &[Val],
) -> JsResult<Val> {
    let factory = eval(ctx, name, source)?;
    crate::js::call_fn_val(ctx, factory, Val::UNDEFINED, args)
}
