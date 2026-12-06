//! Pure PsychoScript (JS) conversion, record-builder, async-method, snapshot-cache, and
//! resource-marshaling helpers shared across plugin services and hosts.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

pub use rune_psychoscript::bridge::{DirectArgs, FnHandle, HostCtx, Key, Session, Val, ValHandle};
pub use rune_psychoscript::{Completer, Data, Host, JsError, JsFn, JsObj, JsResult, JsVal, Record};
use serde::de::DeserializeOwned;

use crate::machines::{Item, Items, Ticket};

// ---- Argument access abstraction --------------------------------------------------------------

/// Uniform read-only argument list shared by direct (`DirectArgs`) and slice (`&[Val]`) callbacks.
pub trait JsArgs {
    fn arg(&self, index: usize) -> Val;
    fn arg_len(&self) -> usize;
    fn arg_is_empty(&self) -> bool {
        self.arg_len() == 0
    }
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

/// Attaches synchronous host method `name` to JS object `obj` using a thread-local direct fn.
pub fn method(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &str,
    f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>) -> JsResult<Val> + 'static,
) {
    let func = ctx.new_local_fn(name, move |ctx, args| f(ctx, args).map_err(|e| e.to_val(ctx)));
    ctx.obj_set_str(obj, name, func);
}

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
    let wrap_val = crate::chunk::eval(ctx, "=opencode.async_track", ASYNC_TRACK_JS)?;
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

/// Creates a host async function wrapped with the VM's in-flight Promise tracker when installed.
pub fn tracked_async_fn(
    ctx: &mut HostCtx<'_>,
    name: &str,
    f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>, Completer) -> JsResult<()> + 'static,
) -> JsResult<Val> {
    let raw = ctx.async_fn(name, move |ctx, args, done| f(ctx, args, done).map_err(|e| e.to_val(ctx)));
    if !ctx.is_fn(raw) {
        return Err(JsError::runtime("failed to wrap async host function"));
    }
    let Some(tracker) = ctx.get_user_data::<AsyncTracker>() else {
        return Ok(raw);
    };
    let args = [raw, tracker.begin.val(ctx), tracker.end.val(ctx)];
    call_fn_val(ctx, tracker.wrap.val(ctx), Val::UNDEFINED, &args)
}

/// Attaches an async Promise-returning host method `name` directly onto JS object `obj`.
pub fn async_method(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &str,
    f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>, Completer) -> JsResult<()> + 'static,
) -> JsResult<()> {
    let func = tracked_async_fn(ctx, name, f)?;
    ctx.obj_set_str(obj, name, func);
    Ok(())
}

/// Builds a plain JS object with `cap` pre-reserved property slots using [`Record`].
#[inline]
pub fn record(ctx: &mut HostCtx<'_>, cap: usize, fill: impl FnOnce(&mut Record<'_, '_>)) -> Val {
    Record::build(ctx, cap, fill)
}

/// Calls JS callable `func` synchronously inside `ctx`, converting a thrown JS value to [`JsError`].
pub fn call_fn_val(ctx: &mut HostCtx<'_>, func: Val, this: Val, args: &[Val]) -> JsResult<Val> {
    ctx.call_fn_val(func, this, args).map_err(|err| JsError::runtime(ctx.format_val(err)))
}

/// Calls `signal.Fire(...args)` on a script signal object inside `ctx`.
pub fn fire_signal(ctx: &mut HostCtx<'_>, signal: Val, args: &[Val]) -> JsResult<()> {
    let key = ctx.key("Fire");
    let fire = ctx.obj_get(signal, key).ok_or_else(|| JsError::type_error("signal is missing Fire method"))?;
    call_fn_val(ctx, fire, signal, args)?;
    Ok(())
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
pub fn arg_val(args: impl JsArgs, index: usize) -> Val {
    args.arg(index)
}

pub fn arg_str(ctx: &HostCtx<'_>, args: impl JsArgs, index: usize) -> JsResult<String> {
    let v = args.arg(index);
    ctx.as_str(v)
        .ok_or_else(|| JsError::type_error(format!("argument {} must be a string, got {}", index + 1, ctx.type_name(v))))
}

pub fn arg_opt_str(ctx: &HostCtx<'_>, args: impl JsArgs, index: usize) -> JsResult<Option<String>> {
    let v = args.arg(index);
    if v.is_nullish() {
        return Ok(None);
    }
    ctx.as_str(v)
        .map(Some)
        .ok_or_else(|| JsError::type_error(format!("argument {} must be a string, got {}", index + 1, ctx.type_name(v))))
}

pub fn arg_f64(args: impl JsArgs, index: usize) -> JsResult<f64> {
    args.arg(index)
        .as_f64()
        .ok_or_else(|| JsError::type_error(format!("argument {} must be a number", index + 1)))
}

pub fn arg_opt_f64(args: impl JsArgs, index: usize) -> JsResult<Option<f64>> {
    let v = args.arg(index);
    if v.is_nullish() {
        return Ok(None);
    }
    v.as_f64()
        .map(Some)
        .ok_or_else(|| JsError::type_error(format!("argument {} must be a number", index + 1)))
}

pub fn arg_i64(args: impl JsArgs, index: usize) -> JsResult<i64> {
    let n = arg_f64(args, index)?;
    if !n.is_finite() {
        return Err(JsError::type_error(format!("argument {} must be a finite integer", index + 1)));
    }
    Ok(n as i64)
}

pub fn arg_opt_i64(args: impl JsArgs, index: usize) -> JsResult<Option<i64>> {
    let Some(n) = arg_opt_f64(args, index)? else { return Ok(None) };
    if !n.is_finite() {
        return Err(JsError::type_error(format!("argument {} must be a finite integer", index + 1)));
    }
    Ok(Some(n as i64))
}

pub fn arg_u64(args: impl JsArgs, index: usize) -> JsResult<u64> {
    let n = arg_f64(args, index)?;
    if !n.is_finite() || n < 0.0 {
        return Err(JsError::type_error(format!("argument {} must be a non-negative integer", index + 1)));
    }
    Ok(n as u64)
}

pub fn arg_opt_u64(args: impl JsArgs, index: usize) -> JsResult<Option<u64>> {
    let Some(n) = arg_opt_f64(args, index)? else { return Ok(None) };
    if !n.is_finite() || n < 0.0 {
        return Err(JsError::type_error(format!("argument {} must be a non-negative integer", index + 1)));
    }
    Ok(Some(n as u64))
}

pub fn arg_bool(args: impl JsArgs, index: usize) -> JsResult<bool> {
    args.arg(index)
        .as_bool()
        .ok_or_else(|| JsError::type_error(format!("argument {} must be a boolean", index + 1)))
}

pub fn arg_opt_bool(args: impl JsArgs, index: usize) -> JsResult<Option<bool>> {
    let v = args.arg(index);
    if v.is_nullish() {
        return Ok(None);
    }
    v.as_bool()
        .map(Some)
        .ok_or_else(|| JsError::type_error(format!("argument {} must be a boolean", index + 1)))
}

pub fn arg_bytes(ctx: &HostCtx<'_>, args: impl JsArgs, index: usize) -> JsResult<Vec<u8>> {
    let v = args.arg(index);
    bytes_of(ctx, v)
        .ok_or_else(|| JsError::type_error(format!("argument {} must be a Uint8Array or string, got {}", index + 1, ctx.type_name(v))))
}

pub fn arg_opt_bytes(ctx: &HostCtx<'_>, args: impl JsArgs, index: usize) -> JsResult<Option<Vec<u8>>> {
    let v = args.arg(index);
    if v.is_nullish() {
        return Ok(None);
    }
    bytes_of(ctx, v)
        .map(Some)
        .ok_or_else(|| JsError::type_error(format!("argument {} must be a Uint8Array or string, got {}", index + 1, ctx.type_name(v))))
}

#[inline]
pub fn arg_data(ctx: &HostCtx<'_>, args: impl JsArgs, index: usize) -> JsResult<Data> {
    val_to_data(ctx, args.arg(index))
}

pub fn arg_decode<T: DeserializeOwned>(ctx: &HostCtx<'_>, args: impl JsArgs, index: usize, label: &str) -> JsResult<T> {
    Data::from_val(ctx, args.arg(index)).decode().map_err(|e| JsError::runtime(format!("{label}: {e}")))
}

pub fn arg_opt_decode<T: DeserializeOwned + Default>(ctx: &HostCtx<'_>, args: impl JsArgs, index: usize, label: &str) -> JsResult<T> {
    let v = args.arg(index);
    if v.is_nullish() {
        return Ok(T::default());
    }
    Data::from_val(ctx, v).decode().map_err(|e| JsError::runtime(format!("{label}: {e}")))
}

pub fn arg_fn(ctx: &mut HostCtx<'_>, args: impl JsArgs, index: usize) -> JsResult<JsFn> {
    let v = args.arg(index);
    JsFn::pin(ctx, v)
        .ok_or_else(|| JsError::type_error(format!("argument {} must be a function, got {}", index + 1, ctx.type_name(v))))
}

pub fn arg_opt_fn(ctx: &mut HostCtx<'_>, args: impl JsArgs, index: usize) -> JsResult<Option<JsFn>> {
    let v = args.arg(index);
    if v.is_nullish() {
        return Ok(None);
    }
    JsFn::pin(ctx, v)
        .map(Some)
        .ok_or_else(|| JsError::type_error(format!("argument {} must be a function, got {}", index + 1, ctx.type_name(v))))
}

pub fn arg_obj(ctx: &mut HostCtx<'_>, args: impl JsArgs, index: usize) -> JsResult<JsObj> {
    let v = args.arg(index);
    JsObj::pin(ctx, v)
        .ok_or_else(|| JsError::type_error(format!("argument {} must be an object, got {}", index + 1, ctx.type_name(v))))
}

pub fn arg_str_vec(ctx: &HostCtx<'_>, args: impl JsArgs, index: usize) -> JsResult<Vec<String>> {
    let v = args.arg(index);
    let len = ctx.array_len(v).ok_or_else(|| {
        JsError::type_error(format!("argument {} must be an array of strings, got {}", index + 1, ctx.type_name(v)))
    })?;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let item = ctx.array_get(v, i).unwrap_or(Val::UNDEFINED);
        let s = ctx.as_str(item).ok_or_else(|| {
            JsError::type_error(format!("argument {}[{}] must be a string, got {}", index + 1, i, ctx.type_name(item)))
        })?;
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

/// The record in `slot` built from `stamp`: `build` runs only when `stamp` moved, deeply
/// freezing the result once on cache miss so object cache hits return the pinned value in O(1)
/// with zero copying (and array cache hits shallow-copy only the outer array over frozen items)
/// while preventing scripts from mutating shared cached state.
pub fn snapshot(
    ctx: &mut HostCtx<'_>,
    slot: &str,
    stamp: u64,
    build: impl FnOnce(&mut HostCtx<'_>) -> JsResult<Val>,
) -> JsResult<Val> {
    let hit = ctx
        .with_user_data::<Snapshots, _>(|s| {
            s.0.get(slot)
                .filter(|(at, _)| *at == stamp)
                .map(|(_, obj)| obj.clone())
        })
        .flatten();
    if let Some(kept) = hit {
        let val = kept.val(ctx);
        return Ok(return_snapshot(ctx, val));
    }
    let built = build(ctx)?;
    if !built.is_obj_ref() || !deep_freeze(ctx, built, 0) || !ctx.obj_is_frozen(built) {
        ctx.with_user_data_mut::<Snapshots, _>(|s| {
            s.0.remove(slot);
        });
        return Ok(return_snapshot(ctx, built));
    }
    let Some(pinned) = JsObj::pin(ctx, built) else {
        ctx.with_user_data_mut::<Snapshots, _>(|s| {
            s.0.remove(slot);
        });
        return Ok(return_snapshot(ctx, built));
    };
    ctx.with_user_data_or_default::<Snapshots, _>(|s| {
        if s.0.len() >= 256 {
            s.0.clear();
        }
        s.0.insert(slot.to_owned(), (stamp, pinned));
    });
    Ok(return_snapshot(ctx, built))
}

// ---- JSON, Data, ServerResource, Hashing, URI, UUID -------------------------------------------

/// Converts a [`serde_json::Value`] directly into a live JS [`Val`].
pub fn json_to_val(ctx: &mut HostCtx<'_>, v: &serde_json::Value) -> Val {
    use serde_json::Value as J;
    match v {
        J::Null => Val::NULL,
        J::Bool(b) => Val::bool(*b),
        J::Number(n) => Val::num(n.as_f64().unwrap_or(0.0)),
        J::String(s) => ctx.new_str(s),
        J::Array(items) => {
            let vals: Vec<Val> = items.iter().map(|item| json_to_val(ctx, item)).collect();
            ctx.new_array_from(&vals)
        }
        J::Object(fields) => {
            let obj = ctx.new_object(fields.len());
            for (k, item) in fields {
                let val = json_to_val(ctx, item);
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

/// A map of `Data` fields, omitting `Data::Nil` entries.
pub fn map(fields: impl IntoIterator<Item = (&'static str, Data)>) -> Data {
    Data::Map(fields.into_iter().filter(|(_, v)| *v != Data::Nil).map(|(k, v)| (k.to_owned(), v)).collect())
}

/// A cached server read (`Server.Resource`): its ticket, and the answer's text and JSON as pinned
/// JS values, built once per answer generation.
#[derive(Default)]
pub struct Resource {
    pub ticket: Ticket,
    pub value: Option<(i64, Option<JsVal>, JsVal)>,
}

/// Converts a [`Resource`]'s current state into a JS `ServerResource` object, caching the decoded
/// text and JSON/items in the VM once per payload generation. When `adopted` is `true` and the
/// materialized `items` array pins cleanly in the VM, drops the duplicate Rust `Body::items`
/// payload immediately; un-adopted VMs (such as tentative hot-reload setup) never clobber the
/// adopted VM's pin or consume `Body::items`.
pub fn resource_value(ctx: &mut HostCtx<'_>, r: &mut Resource, adopted: bool) -> JsResult<Val> {
    let (status, error) = match &r.ticket {
        Ticket::Empty | Ticket::Loading { .. } => ("loading", None),
        Ticket::Ready { .. } => ("ready", None),
        Ticket::Failed { error, .. } => ("error", Some(error.as_str())),
    };
    let Some((generation, payload_generation, has_items, items_dropped)) =
        r.ticket.body().map(|b| (b.generation, b.payload_generation, b.has_items, b.has_items && b.items.is_none()))
    else {
        let out = record(ctx, 5, |o| {
            o.str("status", status);
            o.opt_str("error", error);
            o.int("generation", 0);
        });
        let k = ctx.key("text");
        let empty = ctx.new_str("");
        ctx.obj_set(out, k, empty);
        return Ok(out);
    };
    let vm_id = ctx.vm_id();
    let hit = matches!(
        &r.value,
        Some((pg, text, decoded))
            if *pg == payload_generation
                && decoded.vm_id() == vm_id
                && text.as_ref().is_none_or(|t| t.vm_id() == vm_id)
    );
    // Another VM already pinned and dropped `body.items` (e.g. tentative hot-reload VM calling
    // `Server.Resource` during setup): report loading without allocating `out` or clobbering `r.value`.
    if !hit && items_dropped {
        return Ok(record(ctx, 3, |o| {
            o.str("status", "loading");
            o.int("generation", 0);
            o.str("text", "");
        }));
    }
    let out = record(ctx, 5, |o| {
        o.str("status", status);
        o.opt_str("error", error);
        o.int("generation", generation);
    });
    let (text_val, decoded_val) = match &r.value {
        Some((_, text, decoded)) if hit => {
            (text.as_ref().map_or(Val::UNDEFINED, |t| t.val(ctx)), decoded.val(ctx))
        }
        _ => {
            let Some(body) = r.ticket.body() else {
                return Ok(out);
            };
            let (tv, text_pin) = if body.has_items {
                (Val::UNDEFINED, None)
            } else {
                let s = ctx.new_str(&body.text);
                (s, adopted.then(|| JsVal::pin(ctx, s)).flatten())
            };
            let dv = match &body.items {
                Some(items) => {
                    let list_val = items_value(ctx, &items.list);
                    let rest_val = json_to_val(ctx, &items.rest);
                    ctx.new_array_from(&[list_val, rest_val])
                }
                None => match serde_json::from_str::<serde_json::Value>(&body.text) {
                    Ok(v) => json_to_val(ctx, &v),
                    Err(_) => Val::NULL,
                },
            };
            if adopted && let Some(pin) = JsVal::pin(ctx, dv) {
                r.value = Some((payload_generation, text_pin, pin));
                if has_items && let Some(body_mut) = r.ticket.body_mut() {
                    body_mut.items = None;
                }
            }
            (tv, dv)
        }
    };
    if !text_val.is_nullish() {
        let k = ctx.key("text");
        ctx.obj_set(out, k, text_val);
    }
    if has_items && ctx.array_len(decoded_val) == Some(2) {
        let items = ctx.array_get(decoded_val, 0).unwrap_or(Val::NULL);
        let json = ctx.array_get(decoded_val, 1).unwrap_or(Val::NULL);
        let (k_items, k_json) = (ctx.key("items"), ctx.key("json"));
        ctx.obj_set(out, k_items, items);
        ctx.obj_set(out, k_json, json);
    } else {
        let k_json = ctx.key("json");
        ctx.obj_set(out, k_json, decoded_val);
    }
    Ok(out)
}

/// An answer's listed items (`{ "data": [...] }` or `[...]`), each with its `id`, `type`,
/// `time.created` and JSON, and the rest of the answer; `None` for an answer that lists none.
pub fn split_items(text: &str) -> Option<Items> {
    let mut v: serde_json::Value = serde_json::from_str(text).ok()?;
    let list = match &mut v {
        serde_json::Value::Array(list) => std::mem::take(list),
        serde_json::Value::Object(o) => match o.shift_remove("data") {
            Some(serde_json::Value::Array(list)) => list,
            _ => return None,
        },
        _ => return None,
    };
    let list = list
        .iter()
        .map(|m| Item {
            id: m["id"].as_str().unwrap_or("").to_owned(),
            kind: m["type"].as_str().unwrap_or("").to_owned(),
            created: m["time"]["created"].as_f64(),
            text: m.to_string(),
        })
        .collect();
    Some(Items { list, rest: v })
}

fn items_value(ctx: &mut HostCtx<'_>, items: &[Item]) -> Val {
    let entries: Vec<Val> = items
        .iter()
        .map(|item| {
            record(ctx, 4, |e| {
                e.str("id", &item.id);
                e.str("kind", &item.kind);
                if let Some(at) = item.created {
                    e.num("created", at);
                }
                e.str("text", &item.text);
            })
        })
        .collect();
    ctx.new_array_from(&entries)
}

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
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}
