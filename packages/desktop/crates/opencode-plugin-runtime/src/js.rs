//! Pure PsychoScript (JS) conversion, record-builder, async-bridge, snapshot-cache, and
//! resource-marshaling helpers shared across plugin services and hosts.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

pub use rune_psychoscript::bridge::{DirectArgs, FnHandle, HostCtx, Key, Session, Val, ValHandle};
pub use rune_psychoscript::{Completer, Data, Host, JsError, JsFn, JsObj, JsResult, JsVal, Record};
use serde::de::DeserializeOwned;

use crate::machines::{Item, Items, Ticket};

// ---- Argument access abstraction --------------------------------------------------------------

/// Uniform read-only argument list shared by sync (`DirectArgs`) and async (`&[Val]`) callbacks.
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
    let key = ctx.key(name);
    let func = ctx.new_local_fn(name, move |ctx, args| f(ctx, args).map_err(|e| e.to_val(ctx)));
    ctx.obj_set(obj, key, func);
}

/// Attaches an async Promise-returning method `name` directly onto `obj` during [`Host`] setup.
pub fn host_async_method(
    host: &mut Host<'_>,
    obj: Val,
    name: &str,
    f: impl Fn(&mut HostCtx<'_>, Vec<Val>, Completer) -> JsResult<()> + 'static,
) -> JsResult<()> {
    let func = host.async_function(name, f)?;
    let ctx = host.ctx();
    let key = ctx.key(name);
    ctx.obj_set(obj, key, func);
    Ok(())
}

type AsyncHandler = Rc<dyn Fn(&mut HostCtx<'_>, &[Val], Completer) -> JsResult<()>>;

/// Per-VM async Promise bridge stored in `Session` user data so [`async_method`] can create
/// Promise-returning methods from any `&mut HostCtx` without needing `&mut Host`.
#[derive(Clone)]
struct AsyncBridge {
    bridge_fn: ValHandle,
    handlers: Rc<RefCell<Vec<AsyncHandler>>>,
}

/// Installs the per-VM async bridge (idempotent). Called automatically by
/// [`crate::contribs::register_modules`]. Returns the internal bridge JS function `Val`.
pub fn init_async_bridge(host: &mut Host<'_>) -> JsResult<Val> {
    if let Some(existing) = host.ctx().get_user_data::<AsyncBridge>() {
        return Ok(host.ctx().get_val(existing.bridge_fn));
    }
    let handlers: Rc<RefCell<Vec<AsyncHandler>>> = Rc::default();
    let dispatch = handlers.clone();
    let bridge_val = host.async_function("__asyncBridge", move |ctx, args, done| {
        let Some(slot) = args.first().and_then(|v| v.as_u32()) else {
            return Err(JsError::runtime("async bridge missing handler slot"));
        };
        let handler = dispatch
            .borrow()
            .get(slot as usize)
            .cloned()
            .ok_or_else(|| JsError::runtime("async bridge handler missing"))?;
        handler(ctx, &args[1..], done)
    })?;
    let ctx = host.ctx();
    let bridge_fn = ctx.pin_val(bridge_val);
    ctx.set_user_data(AsyncBridge { bridge_fn, handlers });
    Ok(bridge_val)
}

/// Attaches an async Promise-returning method `name` to `obj` from any `&mut HostCtx` (requires
/// [`init_async_bridge`] or [`crate::contribs::register_modules`] to have run on this VM).
pub fn async_method(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &str,
    f: impl Fn(&mut HostCtx<'_>, &[Val], Completer) -> JsResult<()> + 'static,
) -> JsResult<()> {
    let bridge = ctx.get_user_data::<AsyncBridge>().ok_or_else(|| {
        JsError::runtime("async_method requires init_async_bridge(host) during VM setup")
    })?;
    let bridge_val = ctx.get_val(bridge.bridge_fn);
    async_method_with(ctx, bridge_val, obj, name, f)
}

/// Like [`async_method`], taking an explicit `bridge_fn` returned by [`init_async_bridge`].
pub fn async_method_with(
    ctx: &mut HostCtx<'_>,
    bridge_fn: Val,
    obj: Val,
    name: &str,
    f: impl Fn(&mut HostCtx<'_>, &[Val], Completer) -> JsResult<()> + 'static,
) -> JsResult<()> {
    let bridge = ctx.get_user_data::<AsyncBridge>().ok_or_else(|| {
        JsError::runtime("async_method_with requires init_async_bridge(host) during VM setup")
    })?;
    let slot = {
        let mut list = bridge.handlers.borrow_mut();
        let idx = list.len() as u32;
        list.push(Rc::new(f));
        idx
    };
    let pinned_bridge = JsVal::pin(ctx, bridge_fn)
        .ok_or_else(|| JsError::runtime("async_method_with: failed to pin bridge function"))?;
    let key = ctx.key(name);
    let func = ctx.new_local_fn(name, move |ctx, args| {
        let mut call_args = Vec::with_capacity(args.len() + 1);
        call_args.push(Val::from(slot));
        for i in 0..args.len() {
            call_args.push(args.get(i));
        }
        let target = pinned_bridge.val(ctx);
        ctx.call_fn_val(target, Val::UNDEFINED, &call_args)
    });
    ctx.obj_set(obj, key, func);
    Ok(())
}

/// Attaches a method `name` on `obj` that forwards to an existing Promise-returning `async_fn`
/// with optional fixed leading arguments `prefix` (e.g. a handle id).
pub fn bind_async_method(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    name: &str,
    async_fn: Val,
    prefix: &[Val],
) -> JsResult<()> {
    let pinned_fn = JsVal::pin(ctx, async_fn)
        .ok_or_else(|| JsError::runtime("bind_async_method: failed to pin async_fn"))?;
    let pinned_prefix: Vec<JsVal> = prefix
        .iter()
        .map(|&v| JsVal::pin(ctx, v).ok_or_else(|| JsError::runtime("bind_async_method: failed to pin prefix arg")))
        .collect::<JsResult<_>>()?;
    let key = ctx.key(name);
    let func = ctx.new_local_fn(name, move |ctx, args| {
        let mut call_args = Vec::with_capacity(pinned_prefix.len() + args.len());
        for p in &pinned_prefix {
            call_args.push(p.val(ctx));
        }
        for i in 0..args.len() {
            call_args.push(args.get(i));
        }
        let target = pinned_fn.val(ctx);
        ctx.call_fn_val(target, Val::UNDEFINED, &call_args)
    });
    ctx.obj_set(obj, key, func);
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
    if let Some(bytes) = ctx.as_bytes(v) {
        return Some(bytes.to_vec());
    }
    if let Some(s) = ctx.as_str(v) {
        return Some(s.as_bytes().to_vec());
    }
    ctx.to_string_lossy(v).map(String::into_bytes)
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
    ctx.to_string_lossy(v)
        .ok_or_else(|| JsError::type_error(format!("argument {} must be a string, got {}", index + 1, ctx.type_name(v))))
}

pub fn arg_opt_str(ctx: &HostCtx<'_>, args: impl JsArgs, index: usize) -> JsResult<Option<String>> {
    let v = args.arg(index);
    if v.is_nullish() {
        return Ok(None);
    }
    ctx.to_string_lossy(v)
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
        let s = ctx.to_string_lossy(item).ok_or_else(|| {
            JsError::type_error(format!("argument {}[{}] must be a string, got {}", index + 1, i, ctx.type_name(item)))
        })?;
        out.push(s);
    }
    Ok(out)
}

// ---- Snapshot cache & deep copy ---------------------------------------------------------------

#[derive(Default)]
struct Snapshots(HashMap<String, (u64, JsObj)>);

/// The record in `slot` built from `stamp`: `build` runs only when `stamp` moved, and the script
/// receives its own deep copy of the pinned object (reusing pre-interned keys without re-hashing
/// strings), so mutations by the script never corrupt the cached copy.
pub fn snapshot(
    ctx: &mut HostCtx<'_>,
    slot: &str,
    stamp: u64,
    build: impl FnOnce(&mut HostCtx<'_>) -> JsResult<Val>,
) -> JsResult<Val> {
    if ctx.with_user_data::<Snapshots, _>(|_| ()).is_none() {
        ctx.set_user_data(Snapshots::default());
    }
    let hit = ctx
        .with_user_data::<Snapshots, _>(|s| {
            s.0.get(slot)
                .filter(|(at, _)| *at == stamp)
                .map(|(_, obj)| obj.clone())
        })
        .flatten();
    if let Some(kept) = hit {
        let val = kept.val(ctx);
        return Ok(deep_copy(ctx, val));
    }
    let built = build(ctx)?;
    let Some(pinned) = JsObj::pin(ctx, built) else {
        ctx.with_user_data_mut::<Snapshots, _>(|s| { s.0.remove(slot); });
        return Ok(built);
    };
    ctx.with_user_data_mut::<Snapshots, _>(|s| {
        if s.0.len() >= 256 {
            s.0.clear();
        }
        s.0.insert(slot.to_owned(), (stamp, pinned));
    });
    Ok(deep_copy(ctx, built))
}

/// Deep-copies plain JS objects, arrays, and byte arrays up to 8 levels deep using pre-interned keys.
pub fn deep_copy(ctx: &mut HostCtx<'_>, v: Val) -> Val {
    deep_copy_inner(ctx, v, 0)
}

fn deep_copy_inner(ctx: &mut HostCtx<'_>, v: Val, depth: usize) -> Val {
    if depth >= 8 || !v.is_obj_ref() || ctx.is_fn(v) {
        return v;
    }
    if let Some(bytes) = ctx.as_bytes(v) {
        let copy = bytes.to_vec();
        return ctx.new_bytes(&copy);
    }
    if let Some(len) = ctx.array_len(v) {
        let mut items = Vec::with_capacity(len);
        for i in 0..len {
            items.push(ctx.array_get(v, i).unwrap_or(Val::UNDEFINED));
        }
        let out = ctx.new_array(len);
        for item in items {
            let copied = deep_copy_inner(ctx, item, depth + 1);
            ctx.array_push(out, copied);
        }
        return out;
    }
    if ctx.is_object(v) {
        let mut fields = Vec::new();
        ctx.obj_for_each(v, |name, val| fields.push((name.to_owned(), val)));
        let out = ctx.new_object(fields.len());
        for (name, val) in fields {
            let copied = deep_copy_inner(ctx, val, depth + 1);
            ctx.obj_set_str(out, &name, copied);
        }
        return out;
    }
    v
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
            let arr = ctx.new_array(items.len());
            for item in items {
                let elem = json_to_val(ctx, item);
                ctx.array_push(arr, elem);
            }
            arr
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

#[derive(Clone, Copy)]
struct CtxVmId(u64);

/// Active VM id for `ctx`, cached once per VM in `Session` user data so cross-VM pin lookups
/// (e.g. a `Server.Resource` read during reload before `Half::adopt`) never index stale slots.
fn ctx_vm_id(ctx: &mut HostCtx<'_>) -> Option<u64> {
    if let Some(id) = ctx.get_user_data::<CtxVmId>() {
        return Some(id.0);
    }
    let vm_id = JsVal::pin(ctx, Val::UNDEFINED)?.vm_id();
    ctx.set_user_data(CtxVmId(vm_id));
    Some(vm_id)
}

/// A cached server read (`Server.Resource`): its ticket, and the answer's text and JSON as pinned
/// JS values, built once per answer generation.
#[derive(Default)]
pub struct Resource {
    pub ticket: Ticket,
    pub value: Option<(i64, Option<JsVal>, JsVal)>,
}

/// Converts a [`Resource`]'s current state into a JS `ServerResource` object, caching the decoded
/// text and JSON/items in the VM once per generation.
pub fn resource_value(ctx: &mut HostCtx<'_>, r: &mut Resource) -> JsResult<Val> {
    let (status, error) = match &r.ticket {
        Ticket::Empty | Ticket::Loading { .. } => ("loading", None),
        Ticket::Ready { .. } => ("ready", None),
        Ticket::Failed { error, .. } => ("error", Some(error.as_str())),
    };
    let generation = r.ticket.body().map_or(0, |b| b.generation);
    let out = record(ctx, 5, |o| {
        o.str("status", status);
        o.opt_str("error", error);
        o.int("generation", generation);
    });
    let Some(body) = r.ticket.body() else {
        let k = ctx.key("text");
        let empty = ctx.new_str("");
        ctx.obj_set(out, k, empty);
        return Ok(out);
    };
    let vm_id = ctx_vm_id(ctx);
    let (text_val, decoded_val) = match &r.value {
        Some((g, text, decoded))
            if *g == body.generation
                && vm_id.is_some_and(|id| {
                    decoded.vm_id() == id && text.as_ref().is_none_or(|t| t.vm_id() == id)
                }) =>
        {
            (text.as_ref().map_or(Val::UNDEFINED, |t| t.val(ctx)), decoded.val(ctx))
        }
        _ => {
            let (tv, text_pin) = if body.items.is_some() {
                (Val::UNDEFINED, None)
            } else {
                let s = ctx.new_str(&body.text);
                (s, JsVal::pin(ctx, s))
            };
            let dv = match &body.items {
                Some(items) => {
                    let pair = ctx.new_array(2);
                    let list_val = items_value(ctx, &items.list);
                    let rest_val = json_to_val(ctx, &items.rest);
                    ctx.array_push(pair, list_val);
                    ctx.array_push(pair, rest_val);
                    pair
                }
                None => match serde_json::from_str::<serde_json::Value>(&body.text) {
                    Ok(v) => json_to_val(ctx, &v),
                    Err(_) => Val::NULL,
                },
            };
            if let Some(pin) = JsVal::pin(ctx, dv) {
                r.value = Some((body.generation, text_pin, pin));
            }
            (tv, dv)
        }
    };
    if !text_val.is_nullish() {
        let k = ctx.key("text");
        ctx.obj_set(out, k, text_val);
    }
    if body.items.is_some() && ctx.array_len(decoded_val) == Some(2) {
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
    let list = ctx.new_array(items.len());
    for item in items {
        let entry = record(ctx, 4, |e| {
            e.str("id", &item.id);
            e.str("kind", &item.kind);
            if let Some(at) = item.created {
                e.num("created", at);
            }
            e.str("text", &item.text);
        });
        ctx.array_push(list, entry);
    }
    list
}

/// A memo version hash off a JS value.
pub fn version_hash(ctx: &HostCtx<'_>, v: Val) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    if let Some(b) = v.as_bool() {
        (1u8, b).hash(&mut h);
    } else if let Some(n) = v.as_f64() {
        (2u8, n.to_bits()).hash(&mut h);
    } else if let Some(s) = ctx.to_string_lossy(v) {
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
