//! `Contracts`: values one plugin half provides and others use, across VMs. Plain data crosses
//! as [`Data`]; functions at any path are proxied back into the provider's VM and invalidated
//! when the provider reloads or withdraws.

#![forbid(unsafe_code)]

mod registries;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{Data, JsError, JsFn, JsResult, JsVal};

use crate::Kind;
use crate::bindings::{
    Encoded, HostHandle,
    records::{contribution as contrib_keys, live as live_keys},
    services::contracts as binding,
};
use crate::js::{call_fn_val, data_to_val, method};

/// Host callbacks used by [`build`] to record contract reads, bump surface epochs, trace calls,
/// and invoke a pinned [`JsFn`] inside another plugin VM.
#[derive(Clone, Copy)]
pub struct Hooks {
    pub on_read: fn(&str),
    pub on_registry_read: fn(&str),
    pub on_change: fn(),
    pub trace_on: fn() -> bool,
    pub trace_call: fn(&str, &str, &str, u64),
    /// Invokes a pinned [`JsFn`] belonging to another VM `vm_id` with `args`. Same-VM calls run
    /// re-entrantly on the caller's [`HostCtx`] without calling this hook.
    pub invoke_in_vm: fn(vm_id: u64, f: &JsFn, args: &[Data]) -> Result<Data, String>,
}

thread_local! {
    static CONTRACTS: RefCell<HashMap<String, Provided>> = RefCell::default();
}

/// A value a plugin half provided: plain data, and its functions by path, called in the
/// provider's VM.
struct Provided {
    owner: Rc<str>,
    /// The half that provided it: each half withdraws only its own.
    kind: Kind,
    vm: u64,
    data: Data,
    fns: Vec<(Vec<String>, JsFn)>,
    generation: u64,
}

/// The generation of contract `id` (0 when nothing provides it).
pub fn generation(id: &str) -> u64 {
    CONTRACTS.with_borrow(|c| c.get(id).map_or(0, |p| p.generation))
}

/// The generation of open registry `registry_id` (0 when untouched).
pub fn registry_generation(registry_id: &str) -> u64 {
    registries::generation(registry_id)
}

/// Forgets what plugin `owner`'s `kind` half provided from any VM but `keep`. Returns `true`
/// when at least one contract was removed.
pub fn withdraw_owner(owner: &str, kind: Kind, scope: u64, keep: Option<u64>) -> bool {
    let c_changed = CONTRACTS.with_borrow_mut(|c| {
        let before = c.len();
        c.retain(|_, p| &*p.owner != owner || p.kind != kind || Some(p.vm) == keep);
        before != c.len()
    });
    c_changed | registries::withdraw_owner(owner, kind, scope, keep)
}

pub fn registries_estimated_bytes(seen_bytes: &mut std::collections::HashSet<usize>, data_bytes: fn(&Data) -> usize) -> usize {
    registries::estimated_bytes(seen_bytes, data_bytes)
}

/// Forgets what plugin `owner`'s `kind` half provided specifically from `vm`, leaving sibling
/// windows' contracts untouched. Returns `true` when at least one contract was removed.
pub fn withdraw_vm(owner: &str, kind: Kind, vm: u64) -> bool {
    let c_changed = CONTRACTS.with_borrow_mut(|c| {
        let before = c.len();
        c.retain(|_, p| !(&*p.owner == owner && p.kind == kind && p.vm == vm));
        before != c.len()
    });
    c_changed | registries::withdraw_vm(owner, kind, vm)
}

/// Whether plugin `owner`'s `kind` half currently provides any contract from `vm`.
pub fn owns_any_from_vm(owner: &str, kind: Kind, vm: u64) -> bool {
    CONTRACTS.with_borrow(|c| c.values().any(|p| &*p.owner == owner && p.kind == kind && p.vm == vm))
        || registries::owns_any_from_vm(owner, kind, vm)
}

struct ContractsHost<M> {
    owner: Rc<str>,
    kind: Kind,
    scope: u64,
    get_vm: Rc<dyn Fn() -> u64>,
    make_signal: M,
    hooks: Hooks,
}

impl<M: Fn(&mut HostCtx<'_>, &str) -> JsResult<Val> + 'static> binding::Service
    for ContractsHost<M>
{
    fn provide(
        &self,
        ctx: &mut HostCtx<'_>,
        id: String,
        value: Val,
    ) -> JsResult<HostHandle<spec::Contribution>> {
        let mut fns = Vec::new();
        let data = split(ctx, value, &mut Vec::new(), &mut fns, 0);
        let gen_next = generation(&id) + 1;
        let vm = (self.get_vm)();
        CONTRACTS.with_borrow_mut(|c| {
            c.insert(
                id.clone(),
                Provided {
                    owner: self.owner.clone(),
                    kind: self.kind,
                    vm,
                    data,
                    fns,
                    generation: gen_next,
                },
            );
        });
        (self.hooks.on_change)();
        let handle = ctx.new_object(2);
        let gone = id;
        let owner = self.owner.clone();
        let on_change = self.hooks.on_change;
        method(ctx, handle, contrib_keys::KEY_WITHDRAW.as_str(), move |_, _| {
            CONTRACTS.with_borrow_mut(|c| {
                if c.get(&gone).is_some_and(|p| p.owner == owner) {
                    c.remove(&gone);
                }
            });
            on_change();
            Ok(Val::UNDEFINED)
        });
        method(ctx, handle, contrib_keys::KEY_REFRESH.as_str(), |_, _| Ok(Val::UNDEFINED));
        Ok(HostHandle::new(handle))
    }

    fn r#use(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<HostHandle<spec::Live>> {
        live(ctx, id, self.get_vm.clone(), &self.make_signal, self.hooks).map(HostHandle::new)
    }

    fn summary(
        &self,
        _ctx: &mut HostCtx<'_>,
    ) -> JsResult<Encoded<BTreeMap<String, spec::LiveState>>> {
        let out: BTreeMap<String, spec::LiveState> = CONTRACTS.with_borrow(|c| {
            c.keys().map(|id| (id.clone(), spec::LiveState::Active)).collect()
        });
        Ok(Encoded::Value(out))
    }

    fn register(
        &self,
        ctx: &mut HostCtx<'_>,
        registry_id: String,
        item: Val,
    ) -> JsResult<HostHandle<spec::Contribution>> {
        let snapshot = Data::from_val(ctx, item);
        let vm = (self.get_vm)();
        let scope = self.scope;
        let entry_id = registries::register(&registry_id, self.owner.clone(), self.kind, scope, vm, snapshot)
            .map_err(JsError::runtime)?;
        (self.hooks.on_change)();
        let handle = ctx.new_object(2);
        let gone = registry_id;
        let owner = self.owner.clone();
        let kind = self.kind;
        let on_change = self.hooks.on_change;
        method(ctx, handle, contrib_keys::KEY_WITHDRAW.as_str(), move |_, _| {
            if registries::unregister(&gone, &owner, kind, scope, entry_id) {
                on_change();
            }
            Ok(Val::UNDEFINED)
        });
        method(ctx, handle, contrib_keys::KEY_REFRESH.as_str(), |_, _| Ok(Val::UNDEFINED));
        Ok(HostHandle::new(handle))
    }

    fn registry_changed(
        &self,
        ctx: &mut HostCtx<'_>,
        registry_id: String,
    ) -> JsResult<HostHandle<spec::Signal>> {
        (self.make_signal)(ctx, &format!("Contracts.Registry.{registry_id}.Changed")).map(HostHandle::new)
    }
}

/// Populates the `Contracts` service object (`Provide`, `Use`, `Summary`).
#[allow(clippy::too_many_arguments)]
pub fn build(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    owner: Rc<str>,
    kind: Kind,
    scope: u64,
    get_vm: impl Fn() -> u64 + Clone + 'static,
    make_signal: impl Fn(&mut HostCtx<'_>, &str) -> JsResult<Val> + 'static,
    hooks: Hooks,
) -> JsResult<()> {
    let half = match kind {
        Kind::Window => spec::Half::Window,
        Kind::App => spec::Half::App,
    };
    let get_vm: Rc<dyn Fn() -> u64> = Rc::new(get_vm);
    binding::register(
        ctx,
        obj,
        half,
        Rc::new(ContractsHost { owner, kind, scope, get_vm, make_signal, hooks }),
    )?;
    method(ctx, obj, binding::KEY_LIST.as_str(), move |ctx, args| {
        let id = crate::js::arg_str(ctx, args, 0)?;
        (hooks.on_registry_read)(&id);
        let vals: Vec<Val> = registries::list(&id, scope).iter().map(|d| data_to_val(ctx, d)).collect();
        Ok(ctx.new_array_from(&vals))
    });
    Ok(())
}

/// Splits a provided value into plain data and its functions by path.
fn split(
    ctx: &mut HostCtx<'_>,
    v: Val,
    path: &mut Vec<String>,
    fns: &mut Vec<(Vec<String>, JsFn)>,
    depth: usize,
) -> Data {
    if ctx.is_fn(v) {
        if let Some(f) = JsFn::pin(ctx, v) {
            fns.push((path.clone(), f));
        }
        return Data::Nil;
    }
    if depth < 16 && let Some(len) = ctx.array_len(v) {
        let raw: Vec<Val> = (0..len)
            .map(|i| ctx.array_get(v, i).unwrap_or(Val::UNDEFINED))
            .collect();
        let items = raw
            .into_iter()
            .enumerate()
            .map(|(i, item)| {
                path.push(i.to_string());
                let d = split(ctx, item, path, fns, depth + 1);
                path.pop();
                d
            })
            .collect();
        return Data::List(items);
    }
    if depth < 16 && ctx.is_object(v) {
        let mut entries = Vec::new();
        ctx.obj_for_each(v, |k, val| entries.push((k.to_owned(), val)));
        let mut fields = std::collections::BTreeMap::new();
        for (k, item) in entries {
            path.push(k.clone());
            let d = split(ctx, item, path, fns, depth + 1);
            path.pop();
            if d != Data::Nil {
                fields.insert(k, d);
            }
        }
        return Data::Map(fields);
    }
    if let Some(b) = v.as_bool() {
        return Data::Bool(b);
    }
    if let Some(i) = v.as_i64() {
        return Data::Integer(i);
    }
    if let Some(n) = v.as_f64() {
        return Data::Number(n);
    }
    if let Some(s) = ctx.as_str(v) {
        return Data::String(s);
    }
    if let Some(bytes) = ctx.as_bytes(v) {
        return Data::Bytes(bytes.to_vec());
    }
    Data::Nil
}

fn live(
    ctx: &mut HostCtx<'_>,
    id: String,
    get_vm: Rc<dyn Fn() -> u64>,
    make_signal: &impl Fn(&mut HostCtx<'_>, &str) -> JsResult<Val>,
    hooks: Hooks,
) -> JsResult<Val> {
    let o = ctx.new_object(4);
    let i = id.clone();
    method(ctx, o, live_keys::KEY_STATE.as_str(), move |ctx, _| {
        (hooks.on_read)(&i);
        Ok(ctx.new_str(if generation(&i) > 0 { "active" } else { "pending" }))
    });
    let i = id.clone();
    method(ctx, o, live_keys::KEY_GENERATION.as_str(), move |_, _| {
        (hooks.on_read)(&i);
        Ok(Val::num(generation(&i) as f64))
    });
    let i = id.clone();
    let cached: RefCell<Option<(u64, JsVal)>> = RefCell::new(None);
    method(ctx, o, live_keys::KEY_GET.as_str(), move |ctx, _| {
        (hooks.on_read)(&i);
        let gen_now = generation(&i);
        // The `Ref` drops at the end of this statement, before `val` re-enters the VM.
        let hit = cached.borrow().as_ref().filter(|(g, _)| *g == gen_now).map(|(_, val)| val.clone());
        if let Some(val) = hit {
            return Ok(val.val(ctx));
        }
        let Some((provider_vm, data, fns)) =
            CONTRACTS.with_borrow(|c| c.get(&i).map(|p| (p.vm, p.data.clone(), p.fns.clone())))
        else {
            cached.borrow_mut().take();
            return Ok(Val::NULL);
        };
        let value = data.to_val(ctx);
        for (path, f) in fns {
            let gen_id = i.clone();
            let fn_name = path.join(".");
            let trace_name = fn_name.clone();
            let caller_vm = get_vm.clone();
            let proxy = ctx.new_local_fn(&fn_name, move |ctx, args| {
                if generation(&gen_id) != gen_now {
                    return Err(ctx.error(&format!("contract {gen_id} changed; use Get() again")));
                }
                let data_args: Vec<Data> = (0..args.len())
                    .map(|idx| Data::from_val(ctx, args.get(idx)))
                    .collect();
                let t0 = (hooks.trace_on)().then(rune::time::Instant::now);
                let trace_args = (hooks.trace_on)().then(|| format!("{data_args:?}"));
                let out = if caller_vm() == provider_vm {
                    let js_args: Vec<Val> = data_args.iter().map(|d| d.to_val(ctx)).collect();
                    let target = f.val(ctx);
                    let res = call_fn_val(ctx, target, Val::UNDEFINED, &js_args)
                        .map_err(|e| e.to_val(ctx))?;
                    Data::from_val(ctx, res)
                } else {
                    (hooks.invoke_in_vm)(provider_vm, &f, &data_args)
                        .map_err(|msg| ctx.error(&msg))?
                };
                if let (Some(t0), Some(a)) = (t0, trace_args) {
                    (hooks.trace_call)(&gen_id, &trace_name, &a, t0.elapsed().as_micros() as u64);
                }
                Ok(out.to_val(ctx))
            });
            set_path(ctx, value, &path, proxy)?;
        }
        if let Some(pin) = JsVal::pin(ctx, value) {
            *cached.borrow_mut() = Some((gen_now, pin));
        }
        Ok(value)
    });
    let sig = make_signal(ctx, &format!("Contracts.{id}.Changed"))?;
    ctx.obj_set(o, live_keys::KEY_CHANGED, sig);
    Ok(o)
}

#[cfg(not(target_arch = "wasm32"))]
const ARRAY_SET_JS: &str = "return (function(a, i, v) { a[i] = v; });";

#[derive(Clone)]
struct ArraySetter(JsFn);

fn array_set(ctx: &mut HostCtx<'_>, arr: Val, index: usize, value: Val) -> JsResult<()> {
    let setter = match ctx.get_user_data::<ArraySetter>() {
        Some(s) => s.0,
        None => {
            #[cfg(not(target_arch = "wasm32"))]
            let f_val = crate::chunk::eval(ctx, "=@opencode/contracts", ARRAY_SET_JS)?;
            #[cfg(target_arch = "wasm32")]
            let f_val = crate::chunk::eval_precompiled(ctx, "=@opencode/contracts")?;
            let f = JsFn::pin(ctx, f_val)
                .ok_or_else(|| JsError::runtime("contracts: failed to pin array setter"))?;
            ctx.set_user_data(ArraySetter(f.clone()));
            f
        }
    };
    let f_val = setter.val(ctx);
    call_fn_val(ctx, f_val, Val::UNDEFINED, &[arr, Val::from(index), value])?;
    Ok(())
}

fn set_path(ctx: &mut HostCtx<'_>, root: Val, path: &[String], v: Val) -> JsResult<()> {
    if !root.is_obj_ref() {
        return Ok(());
    }
    let mut curr = root;
    for (n, segment) in path.iter().enumerate() {
        let last = n + 1 == path.len();
        if let Some(idx) = segment.parse::<usize>().ok().filter(|_| ctx.is_array(curr)) {
            if last {
                return array_set(ctx, curr, idx, v);
            }
            let next = match ctx.array_get(curr, idx) {
                Some(existing) if existing.is_obj_ref() => existing,
                _ => {
                    let obj = ctx.new_object(2);
                    array_set(ctx, curr, idx, obj)?;
                    obj
                }
            };
            curr = next;
        } else {
            if last {
                ctx.obj_set_str(curr, segment, v);
                return Ok(());
            }
            let next = match ctx.obj_get_str(curr, segment) {
                Some(existing) if existing.is_obj_ref() => existing,
                _ => {
                    let obj = ctx.new_object(2);
                    ctx.obj_set_str(curr, segment, obj);
                    obj
                }
            };
            curr = next;
        }
    }
    Ok(())
}
