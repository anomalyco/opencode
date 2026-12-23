//! Pure PsychoScript (JS) conversion, record-builder, async-method, snapshot-cache, and
//! resource-marshaling helpers shared across plugin services and hosts.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

pub use rune_psychoscript::bridge::{DirectArgs, FnHandle, HostCtx, Key, Session, Val, ValHandle};
pub use rune_psychoscript::{Completer, Data, Host, JsError, JsFn, JsObj, JsResult, JsVal, Record};
use serde::de::DeserializeOwned;

mod de;

// ---- Argument access abstraction --------------------------------------------------------------

/// Uniform read-only argument list shared by direct (`DirectArgs`) and slice (`&[Val]`) callbacks.
pub trait JsArgs {
    fn arg(&self, index: usize) -> Val;
    fn arg_len(&self) -> usize;
}

impl JsArgs for DirectArgs<'_> {
    #[inline(always)]
    fn arg(&self, index: usize) -> Val { self.get(index) }
    #[inline(always)]
    fn arg_len(&self) -> usize { self.len() }
}

impl JsArgs for [Val] {
    #[inline(always)]
    fn arg(&self, index: usize) -> Val { self.get(index).copied().unwrap_or(Val::UNDEFINED) }
    #[inline(always)]
    fn arg_len(&self) -> usize { self.len() }
}

impl JsArgs for Vec<Val> {
    #[inline(always)]
    fn arg(&self, index: usize) -> Val { self.get(index).copied().unwrap_or(Val::UNDEFINED) }
    #[inline(always)]
    fn arg_len(&self) -> usize { self.len() }
}

impl<T: JsArgs + ?Sized> JsArgs for &T {
    #[inline(always)]
    fn arg(&self, index: usize) -> Val { (**self).arg(index) }
    #[inline(always)]
    fn arg_len(&self) -> usize { (**self).arg_len() }
}

// ---- Host method & async Promise binding ------------------------------------------------------

type SyncMethodFn = Box<dyn Fn(&mut HostCtx<'_>, DirectArgs<'_>) -> JsResult<Val>>;
type AsyncMethodFn = Box<dyn Fn(&mut HostCtx<'_>, DirectArgs<'_>, Completer) -> JsResult<()>>;

#[inline(never)]
fn method_boxed(ctx: &mut HostCtx<'_>, obj: Val, name: &str, f: SyncMethodFn) {
    let func = ctx.new_local_fn(name, move |ctx, args| f(ctx, args).map_err(|e| e.to_val(ctx)));
    ctx.obj_set_str(obj, name, func);
}

/// Attaches synchronous host method `name` to JS object `obj` using a thread-local direct fn.
#[inline]
pub fn method(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &str,
    f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>) -> JsResult<Val> + 'static,
) {
    method_boxed(ctx, obj, name, Box::new(f));
}

#[cfg(not(target_arch = "wasm32"))]
const ASYNC_TRACK_JS: &str = r#"
return (function(inner, begin, end) {
  return function() {
    begin();
    let settled = false;
    function finish() {
      if (!settled) { settled = true; end(); }
    }
    try {
      const p = inner.apply(this, arguments);
      if (p && typeof p.then === "function") {
        p.then(finish, finish);
      } else {
        finish();
      }
      return p;
    } catch (e) {
      finish();
      throw e;
    }
  };
});
"#;

#[derive(Clone)]
struct AsyncTracker {
    wrap: JsFn,
    begin: JsFn,
    end: JsFn,
}

/// Installs a per-VM counter tracking in-flight host async Promises created via
/// [`tracked_async_fn`] / [`async_method`] until they settle.
pub fn install_async_tracker(ctx: &mut HostCtx<'_>, count: Arc<AtomicU32>) -> JsResult<()> {
    #[cfg(not(target_arch = "wasm32"))]
    let wrap_val = crate::chunk::eval(ctx, "=opencode.async_track", ASYNC_TRACK_JS)?;
    #[cfg(target_arch = "wasm32")]
    let wrap_val = crate::chunk::eval_precompiled(ctx, "=opencode.async_track")?;
    let wrap = JsFn::pin(ctx, wrap_val)
        .ok_or_else(|| JsError::runtime("failed to pin async tracker wrapper"))?;
    let inc = count.clone();
    let begin_val = ctx.new_local_fn("async_track.begin", move |_, _| {
        inc.fetch_add(1, Ordering::Relaxed);
        Ok(Val::UNDEFINED)
    });
    let begin = JsFn::pin(ctx, begin_val)
        .ok_or_else(|| JsError::runtime("failed to pin async tracker begin"))?;
    let end_val = ctx.new_local_fn("async_track.end", move |_, _| {
        let mut cur = count.load(Ordering::Relaxed);
        while cur > 0 {
            match count.compare_exchange_weak(cur, cur - 1, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(next) => cur = next,
            }
        }
        Ok(Val::UNDEFINED)
    });
    let end = JsFn::pin(ctx, end_val)
        .ok_or_else(|| JsError::runtime("failed to pin async tracker end"))?;
    ctx.set_user_data(AsyncTracker { wrap, begin, end });
    Ok(())
}

fn finish_tracked_async(ctx: &mut HostCtx<'_>, raw: Val) -> JsResult<Val> {
    if !ctx.is_fn(raw) {
        return Err(JsError::runtime("failed to wrap async host function"));
    }
    let Some(tracker) = ctx.get_user_data::<AsyncTracker>() else {
        return Ok(raw);
    };
    let args = [raw, tracker.begin.val(ctx), tracker.end.val(ctx)];
    call_fn_val(ctx, tracker.wrap.val(ctx), Val::UNDEFINED, &args)
}

#[inline(never)]
fn tracked_async_fn_boxed(ctx: &mut HostCtx<'_>, name: &str, f: AsyncMethodFn) -> JsResult<Val> {
    let raw =
        ctx.async_fn(name, move |ctx, args, done| f(ctx, args, done).map_err(|e| e.to_val(ctx)));
    finish_tracked_async(ctx, raw)
}

#[inline(never)]
fn async_method_boxed(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &str,
    f: AsyncMethodFn,
) -> JsResult<()> {
    let func = tracked_async_fn_boxed(ctx, name, f)?;
    ctx.obj_set_str(obj, name, func);
    Ok(())
}

/// Creates a host async function wrapped with the VM's in-flight Promise tracker when installed.
#[inline]
pub fn tracked_async_fn(
    ctx: &mut HostCtx<'_>,
    name: &str,
    f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>, Completer) -> JsResult<()> + 'static,
) -> JsResult<Val> {
    tracked_async_fn_boxed(ctx, name, Box::new(f))
}

/// Attaches an async Promise-returning host method `name` directly onto JS object `obj`.
#[inline]
pub fn async_method(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &str,
    f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>, Completer) -> JsResult<()> + 'static,
) -> JsResult<()> {
    async_method_boxed(ctx, obj, name, Box::new(f))
}

#[inline(never)]
fn record_dyn(
    ctx: &mut HostCtx<'_>,
    cap: usize,
    fill: &mut dyn FnMut(&mut Record<'_, '_>),
) -> Val {
    Record::build(ctx, cap, fill)
}

/// Builds a plain JS object with `cap` pre-reserved property slots using [`Record`].
#[inline]
pub fn record(ctx: &mut HostCtx<'_>, cap: usize, fill: impl FnOnce(&mut Record<'_, '_>)) -> Val {
    let mut fill = Some(fill);
    record_dyn(ctx, cap, &mut |rec| {
        if let Some(f) = fill.take() {
            f(rec);
        }
    })
}

/// Calls JS callable `func` synchronously inside `ctx`, converting a thrown JS value to [`JsError`].
pub fn call_fn_val(ctx: &mut HostCtx<'_>, func: Val, this: Val, args: &[Val]) -> JsResult<Val> {
    ctx.call_fn_val(func, this, args).map_err(|err| JsError::runtime(ctx.format_val(err)))
}

// ---- Value & typed argument extractors --------------------------------------------------------

/// Converts a live JS [`Val`] to owned [`Data`].
#[inline]
pub fn val_to_data(ctx: &HostCtx<'_>, v: Val) -> JsResult<Data> {
    Ok(Data::from_val(ctx, v))
}

/// Materializes owned [`Data`] into the live VM as a [`Val`].
#[inline]
pub fn data_to_val(ctx: &mut HostCtx<'_>, d: &Data) -> Val {
    d.to_val(ctx)
}

/// Extracts raw bytes from a JS `Uint8Array` / `ArrayBuffer` OR a UTF-8 JS `string`.
pub fn bytes_of(ctx: &HostCtx<'_>, v: Val) -> Option<Vec<u8>> {
    ctx.as_bytes(v).or_else(|| ctx.as_str(v).map(String::into_bytes))
}

/// Creates a JS `Uint8Array` holding a copy of `bytes`.
#[inline]
pub fn make_bytes(ctx: &mut HostCtx<'_>, bytes: &[u8]) -> Val {
    ctx.new_bytes(bytes)
}

#[inline(always)]
pub fn arg_val(args: DirectArgs<'_>, index: usize) -> Val {
    args.get(index)
}

#[inline]
fn opt_arg<T>(
    args: DirectArgs<'_>,
    index: usize,
    parse: impl FnOnce(Val) -> JsResult<T>,
) -> JsResult<Option<T>> {
    let v = args.get(index);
    if v.is_nullish() { Ok(None) } else { parse(v).map(Some) }
}

/// Decodes `data` directly via Serde without allocating an intermediate `serde_json::Value` tree.
pub fn decode_data<T: DeserializeOwned>(data: &Data) -> Result<T, serde_json::Error> {
    de::deserialize_data(data)
}

#[cold]
#[inline(never)]
pub(crate) fn decode_err(label: &str, err: serde_json::Error) -> JsError {
    JsError::runtime(format!("{label}: {err}"))
}

#[inline(never)]
fn decode_val_dyn(
    ctx: &HostCtx<'_>,
    val: Val,
    label: &str,
    parse: &mut dyn FnMut(&Data) -> Result<(), serde_json::Error>,
) -> JsResult<()> {
    let data = Data::from_val(ctx, val);
    parse(&data).map_err(|e| decode_err(label, e))
}

#[inline(never)]
fn decode_opt_arg_dyn(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
    label: &str,
    parse: &mut dyn FnMut(&Data) -> Result<(), serde_json::Error>,
) -> JsResult<()> {
    let val = args.get(index);
    if val.is_nullish() {
        return Ok(());
    }
    decode_val_dyn(ctx, val, label, parse)
}

pub(crate) fn decode_val_as<T: DeserializeOwned>(
    ctx: &HostCtx<'_>,
    val: Val,
    label: &str,
) -> JsResult<T> {
    let mut out = None;
    decode_val_dyn(ctx, val, label, &mut |data| {
        out = Some(de::deserialize_data::<T>(data)?);
        Ok(())
    })?;
    let Some(value) = out else {
        unreachable!("decode_val_dyn invokes parse before returning Ok");
    };
    Ok(value)
}

pub(crate) fn decode_opt_arg_as<T: DeserializeOwned>(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
    label: &str,
) -> JsResult<Option<T>> {
    let mut out = None;
    decode_opt_arg_dyn(ctx, args, index, label, &mut |data| {
        out = Some(de::deserialize_data::<T>(data)?);
        Ok(())
    })?;
    Ok(out)
}

#[cold]
#[inline(never)]
fn arg_expected_err(index: usize, expected: &'static str) -> JsError {
    JsError::type_error(format!("argument {} must be {expected}", index + 1))
}

#[cold]
#[inline(never)]
fn arg_type_err(ctx: &HostCtx<'_>, v: Val, index: usize, expected: &'static str) -> JsError {
    JsError::type_error(format!(
        "argument {} must be {expected}, got {}",
        index + 1,
        ctx.type_name(v)
    ))
}

#[cold]
#[inline(never)]
fn arg_elem_type_err(ctx: &HostCtx<'_>, item: Val, index: usize, elem: usize) -> JsError {
    JsError::type_error(format!(
        "argument {}[{elem}] must be a string, got {}",
        index + 1,
        ctx.type_name(item)
    ))
}

#[cold]
#[inline(never)]
pub(crate) fn non_string_arg_err(ctx: &HostCtx<'_>, v: Val, index: usize) -> JsError {
    arg_type_err(ctx, v, index, "a string")
}

fn parse_str(ctx: &HostCtx<'_>, v: Val, index: usize) -> JsResult<String> {
    ctx.as_str(v).ok_or_else(|| non_string_arg_err(ctx, v, index))
}

fn parse_f64(v: Val, index: usize) -> JsResult<f64> {
    v.as_f64().ok_or_else(|| arg_expected_err(index, "a number"))
}

fn parse_i64(v: Val, index: usize) -> JsResult<i64> {
    let n = parse_f64(v, index)?;
    if !n.is_finite() {
        return Err(arg_expected_err(index, "a finite integer"));
    }
    Ok(n as i64)
}

fn parse_u64(v: Val, index: usize) -> JsResult<u64> {
    let n = parse_f64(v, index)?;
    if !n.is_finite() || n < 0.0 {
        return Err(arg_expected_err(index, "a non-negative integer"));
    }
    Ok(n as u64)
}

fn parse_bool(v: Val, index: usize) -> JsResult<bool> {
    v.as_bool().ok_or_else(|| arg_expected_err(index, "a boolean"))
}

fn parse_bytes(ctx: &HostCtx<'_>, v: Val, index: usize) -> JsResult<Vec<u8>> {
    bytes_of(ctx, v).ok_or_else(|| arg_type_err(ctx, v, index, "a Uint8Array or string"))
}

pub fn arg_str(ctx: &HostCtx<'_>, args: DirectArgs<'_>, index: usize) -> JsResult<String> {
    parse_str(ctx, args.get(index), index)
}

pub fn arg_opt_str(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
) -> JsResult<Option<String>> {
    opt_arg(args, index, |v| parse_str(ctx, v, index))
}

pub fn arg_f64(args: DirectArgs<'_>, index: usize) -> JsResult<f64> {
    parse_f64(args.get(index), index)
}

pub fn arg_opt_f64(args: DirectArgs<'_>, index: usize) -> JsResult<Option<f64>> {
    opt_arg(args, index, |v| parse_f64(v, index))
}

pub fn arg_i64(args: DirectArgs<'_>, index: usize) -> JsResult<i64> {
    parse_i64(args.get(index), index)
}

pub fn arg_opt_i64(args: DirectArgs<'_>, index: usize) -> JsResult<Option<i64>> {
    opt_arg(args, index, |v| parse_i64(v, index))
}

pub fn arg_u64(args: DirectArgs<'_>, index: usize) -> JsResult<u64> {
    parse_u64(args.get(index), index)
}

pub fn arg_opt_u64(args: DirectArgs<'_>, index: usize) -> JsResult<Option<u64>> {
    opt_arg(args, index, |v| parse_u64(v, index))
}

pub fn arg_bool(args: DirectArgs<'_>, index: usize) -> JsResult<bool> {
    parse_bool(args.get(index), index)
}

pub fn arg_opt_bool(args: DirectArgs<'_>, index: usize) -> JsResult<Option<bool>> {
    opt_arg(args, index, |v| parse_bool(v, index))
}

pub fn arg_bytes(ctx: &HostCtx<'_>, args: DirectArgs<'_>, index: usize) -> JsResult<Vec<u8>> {
    parse_bytes(ctx, args.get(index), index)
}

pub fn arg_opt_bytes(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
) -> JsResult<Option<Vec<u8>>> {
    opt_arg(args, index, |v| parse_bytes(ctx, v, index))
}

pub fn arg_data(ctx: &HostCtx<'_>, args: DirectArgs<'_>, index: usize) -> JsResult<Data> {
    val_to_data(ctx, args.get(index))
}

#[inline]
pub fn arg_decode<T: DeserializeOwned>(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
    label: &str,
) -> JsResult<T> {
    decode_val_as(ctx, args.get(index), label)
}

#[inline]
pub fn arg_opt_decode<T: DeserializeOwned + Default>(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
    label: &str,
) -> JsResult<T> {
    Ok(decode_opt_arg_as::<T>(ctx, args, index, label)?.unwrap_or_default())
}

pub fn arg_fn(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, index: usize) -> JsResult<JsFn> {
    let v = args.get(index);
    JsFn::pin(ctx, v).ok_or_else(|| arg_type_err(ctx, v, index, "a function"))
}

pub fn arg_str_vec(ctx: &HostCtx<'_>, args: DirectArgs<'_>, index: usize) -> JsResult<Vec<String>> {
    let v = args.get(index);
    let len = ctx.array_len(v).ok_or_else(|| arg_type_err(ctx, v, index, "an array of strings"))?;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let item = ctx.array_get(v, i).unwrap_or(Val::UNDEFINED);
        let s = ctx.as_str(item).ok_or_else(|| arg_elem_type_err(ctx, item, index, i))?;
        out.push(s);
    }
    Ok(out)
}

// ---- Snapshot cache ---------------------------------------------------------------------------

#[derive(Default)]
struct Snapshots(HashMap<String, (u64, JsObj)>);

/// Recursively freezes a host-built snapshot value in place using native `HostCtx::obj_freeze`
/// (zero JS evaluation, immune to tampered JS globals). Returns `false` if any reachable node is
/// a byte buffer/typed array, exceeds depth 8, or cannot be frozen.
fn deep_freeze(ctx: &mut HostCtx<'_>, val: Val, depth: usize) -> bool {
    if !val.is_obj_ref() {
        return true;
    }
    if depth >= 8 || ctx.is_bytes(val) {
        return false;
    }
    if ctx.obj_is_frozen(val) {
        return true;
    }
    if !ctx.obj_freeze(val) {
        return false;
    }
    let mut children = Vec::new();
    if ctx.is_array(val) {
        let Some(len) = ctx.array_len(val) else {
            return false;
        };
        for i in 0..len {
            if let Some(item) = ctx.array_get(val, i)
                && item.is_obj_ref()
            {
                children.push(item);
            }
        }
    } else {
        ctx.obj_for_each(val, |_, item| {
            if item.is_obj_ref() {
                children.push(item);
            }
        });
    }
    for child in children {
        if !deep_freeze(ctx, child, depth + 1) {
            return false;
        }
    }
    true
}

/// Returns `val` directly for frozen objects, or a fresh mutable outer array over the cached
/// frozen elements when `val` is an array so callers can `.sort()` / `.reverse()` / `.push()`
/// list snapshots without mutating shared cached state.
fn return_snapshot(ctx: &mut HostCtx<'_>, val: Val) -> Val {
    let Some(len) = ctx.array_len(val) else {
        return val;
    };
    let mut elems = Vec::with_capacity(len);
    for i in 0..len {
        elems.push(ctx.array_get(val, i).unwrap_or(Val::UNDEFINED));
    }
    ctx.new_array_from(&elems)
}

fn snapshot_hit(ctx: &mut HostCtx<'_>, slot: &str, stamp: u64) -> Option<Val> {
    let kept = ctx
        .with_user_data::<Snapshots, _>(|s| {
            s.0.get(slot).filter(|(at, _)| *at == stamp).map(|(_, obj)| obj.clone())
        })
        .flatten()?;
    let val = kept.val(ctx);
    Some(return_snapshot(ctx, val))
}

fn snapshot_store(ctx: &mut HostCtx<'_>, slot: &str, stamp: u64, built: Val) -> Val {
    let pinned = if built.is_obj_ref() && deep_freeze(ctx, built, 0) && ctx.obj_is_frozen(built) {
        JsObj::pin(ctx, built)
    } else {
        None
    };
    match pinned {
        Some(pinned) => {
            ctx.with_user_data_or_default::<Snapshots, _>(|s| {
                if let Some(entry) = s.0.get_mut(slot) {
                    *entry = (stamp, pinned);
                } else {
                    if s.0.len() >= 256 {
                        s.0.clear();
                    }
                    s.0.insert(slot.to_owned(), (stamp, pinned));
                }
            });
        }
        None => {
            ctx.with_user_data_mut::<Snapshots, _>(|s| {
                s.0.remove(slot);
            });
        }
    }
    return_snapshot(ctx, built)
}

#[inline(never)]
fn snapshot_dyn(
    ctx: &mut HostCtx<'_>,
    slot: &str,
    stamp: u64,
    build: &mut dyn FnMut(&mut HostCtx<'_>) -> Option<JsResult<Val>>,
) -> JsResult<Val> {
    if let Some(hit) = snapshot_hit(ctx, slot, stamp) {
        return Ok(hit);
    }
    let Some(built) = build(ctx) else {
        return Err(JsError::runtime("snapshot builder already consumed"));
    };
    Ok(snapshot_store(ctx, slot, stamp, built?))
}

/// The record in `slot` built from `stamp`: `build` runs only when `stamp` moved, deeply
/// freezing the result once on cache miss so object cache hits return the pinned value in O(1)
/// with zero copying (and array cache hits shallow-copy only the outer array over frozen items)
/// while preventing scripts from mutating shared cached state.
#[inline]
pub fn snapshot(
    ctx: &mut HostCtx<'_>,
    slot: &str,
    stamp: u64,
    build: impl FnOnce(&mut HostCtx<'_>) -> JsResult<Val>,
) -> JsResult<Val> {
    let mut build = Some(build);
    snapshot_dyn(ctx, slot, stamp, &mut |ctx| build.take().map(|f| f(ctx)))
}

// ---- JSON, Data, ServerResource, Hashing, URI, UUID -------------------------------------------

const MAX_JSON_TO_VAL_DEPTH: usize = 64;

/// Converts a [`serde_json::Value`] directly into a live JS [`Val`].
/// Caps recursion at 64 levels (returning `Val::NULL` beyond that, matching `Data::to_val`).
pub fn json_to_val(ctx: &mut HostCtx<'_>, v: &serde_json::Value) -> Val {
    json_to_val_depth(ctx, v, 0)
}

fn json_to_val_depth(ctx: &mut HostCtx<'_>, v: &serde_json::Value, depth: usize) -> Val {
    use serde_json::Value as J;
    if depth >= MAX_JSON_TO_VAL_DEPTH {
        return Val::NULL;
    }
    match v {
        J::Null => Val::NULL,
        J::Bool(b) => Val::bool(*b),
        J::Number(n) => Val::num(n.as_f64().unwrap_or(0.0)),
        J::String(s) => ctx.new_str(s),
        J::Array(items) => {
            let vals: Vec<Val> =
                items.iter().map(|item| json_to_val_depth(ctx, item, depth + 1)).collect();
            ctx.new_array_from(&vals)
        }
        J::Object(fields) => {
            let obj = ctx.new_object(fields.len());
            for (k, item) in fields {
                let val = json_to_val_depth(ctx, item, depth + 1);
                ctx.obj_set_str(obj, k, val);
            }
            obj
        }
    }
}

/// A JSON value as [`Data`], for a completer.
#[inline]
pub fn json_to_data(v: &serde_json::Value) -> Data {
    Data::from_json(v)
}

/// Converts an owned JSON value into [`Data`] without cloning strings or object keys, matching
/// [`json_to_data`] (`Data::from_json`).
#[inline(never)]
pub fn json_into_data(v: serde_json::Value) -> Data {
    use serde_json::Value as J;
    match v {
        J::Null => Data::Nil,
        J::Bool(b) => Data::Bool(b),
        J::Number(n) => {
            n.as_i64().map_or_else(|| Data::Number(n.as_f64().unwrap_or(0.0)), Data::Integer)
        }
        J::String(s) => Data::String(s),
        J::Array(items) => Data::List(items.into_iter().map(json_into_data).collect()),
        J::Object(fields) => {
            let mut out = BTreeMap::new();
            for (k, item) in fields {
                out.insert(k, json_into_data(item));
            }
            Data::Map(out)
        }
    }
}

#[inline(never)]
fn map_dyn(fields: &mut dyn Iterator<Item = (&'static str, Data)>) -> Data {
    let mut out = BTreeMap::new();
    for (k, v) in fields {
        if v != Data::Nil {
            out.insert(k.to_owned(), v);
        }
    }
    Data::Map(out)
}

/// A map of `Data` fields, omitting `Data::Nil` entries.
#[inline]
pub fn map(fields: impl IntoIterator<Item = (&'static str, Data)>) -> Data {
    let mut iter = fields.into_iter();
    map_dyn(&mut iter)
}

#[path = "js_resource.rs"]
mod js_resource;
pub use js_resource::{
    BodyPresence, CachedPayload, CachedResource, Resource, approx_fetched_bytes,
    evict_resources_lru, next_resource_tick, resource_value, split_items,
};

/// A memo version hash off a JS value.
pub fn version_hash(ctx: &HostCtx<'_>, v: Val) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    if let Some(b) = v.as_bool() {
        (1u8, b).hash(&mut h);
    } else if let Some(n) = v.as_f64() {
        (2u8, n.to_bits()).hash(&mut h);
    } else if let Some(s) = ctx.as_str(v) {
        (3u8, s.as_bytes()).hash(&mut h);
    } else {
        0u8.hash(&mut h);
    }
    h.finish()
}

/// `encodeURIComponent`.
pub fn encode_uri(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.extend(['%', HEX[usize::from(b >> 4)] as char, HEX[usize::from(b & 15)] as char]);
        }
    }
    out
}

/// A random version 4 UUID (`crypto.randomUUID()`), from the system's secure source.
pub fn random_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        use std::hash::BuildHasher;
        for (i, chunk) in bytes.chunks_mut(8).enumerate() {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_usize(i);
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(36);
    for (i, b) in bytes.into_iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0x0f)] as char);
    }
    out
}
