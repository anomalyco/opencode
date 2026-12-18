//! `Contracts`: values one plugin half provides and others use, across VMs. Plain data crosses
//! as [`Data`]; functions at any path are proxied back into the provider's VM and invalidated
//! when the provider reloads or withdraws.

#![forbid(unsafe_code)]

mod registries;

use std::cell::{Cell, RefCell};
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
    /// Whether `vm_id` is currently reachable to execute contract calls (never called while
    /// `CONTRACTS` is borrowed).
    pub is_vm_live: fn(vm_id: u64) -> bool,
}

thread_local! {
    /// Monotonic generation shared across all contracts (never resets on withdraw, preventing ABA
    /// proxy cache hits when a provider sleeps or reloads and re-provides on a new VM).
    static NEXT_GEN: Cell<u64> = const { Cell::new(1) };
    static CONTRACTS: RefCell<HashMap<String, Vec<Provided>>> = RefCell::default();
}

#[inline]
fn bump_gen() -> u64 {
    NEXT_GEN.with(|cell| {
        let g = cell.get();
        cell.set(g.wrapping_add(1).max(1));
        g
    })
}

/// A value a plugin half provided: plain data, and its functions by path, called in the
/// provider's VM. `scope` is `0` for `Kind::App` (shared across windows) and the host window's
/// non-zero scope token for `Kind::Window`.
struct Provided {
    owner: Rc<str>,
    /// The half that provided it: each half withdraws only its own.
    kind: Kind,
    scope: u64,
    vm: u64,
    data: Data,
    fns: Vec<(Vec<String>, JsFn)>,
    generation: u64,
}

fn find_by_gen<'a>(
    c: &'a HashMap<String, Vec<Provided>>,
    id: &str,
    scope: u64,
    gen_now: u64,
    vm: u64,
) -> Option<&'a Provided> {
    c.get(id)?
        .iter()
        .find(|p| (p.scope == scope || p.scope == 0) && p.generation == gen_now && p.vm == vm)
}

/// Returns the newest live `(generation, vm)` entry for `(id, want_scope)` without holding a
/// `CONTRACTS` borrow across `is_vm_live`. Avoids heap allocation when at most one entry exists.
fn pick_live(
    id: &str,
    want_scope: u64,
    caller_vm: Option<u64>,
    is_vm_live: &mut impl FnMut(u64) -> bool,
) -> Option<(u64, u64)> {
    let (first, more) = CONTRACTS.with_borrow(|c| {
        let Some(slot) = c.get(id) else {
            return (None, false);
        };
        let mut iter = slot.iter().rev().filter(|p| p.scope == want_scope);
        let first = iter.next().map(|p| (p.generation, p.vm));
        let more = iter.next().is_some();
        (first, more)
    });
    if let Some((g, vm)) = first
        && vm != 0
        && (caller_vm == Some(vm) || is_vm_live(vm))
    {
        return Some((g, vm));
    }
    if !more {
        return None;
    }
    let rest: Vec<(u64, u64)> = CONTRACTS.with_borrow(|c| {
        c.get(id)
            .map(|slot| {
                slot.iter()
                    .rev()
                    .filter(|p| p.scope == want_scope)
                    .skip(1)
                    .map(|p| (p.generation, p.vm))
                    .collect()
            })
            .unwrap_or_default()
    });
    rest.into_iter()
        .find(|&(_, vm)| vm != 0 && (caller_vm == Some(vm) || is_vm_live(vm)))
}

fn live_meta_in(
    id: &str,
    scope: u64,
    caller_vm: Option<u64>,
    mut is_vm_live: impl FnMut(u64) -> bool,
) -> Option<(u64, u64)> {
    if scope != 0
        && let Some(hit) = pick_live(id, scope, caller_vm, &mut is_vm_live)
    {
        return Some(hit);
    }
    pick_live(id, 0, caller_vm, &mut is_vm_live)
}

/// The generation of contract `id` visible to `scope` whose provider VM satisfies `is_vm_live`
/// (0 when nothing live provides it).
pub fn live_generation(id: &str, scope: u64, is_vm_live: impl FnMut(u64) -> bool) -> u64 {
    live_meta_in(id, scope, None, is_vm_live).map_or(0, |(g, _)| g)
}

/// The generation of open registry `registry_id` (0 when untouched).
pub fn registry_generation(registry_id: &str) -> u64 {
    registries::generation(registry_id)
}

/// Forgets what plugin `owner`'s `kind` half provided in `scope` from any VM but `keep`.
/// Returns `true` when at least one contract or registry entry was removed.
pub fn withdraw_owner(owner: &str, kind: Kind, scope: u64, keep: Option<u64>) -> bool {
    let c_changed = CONTRACTS
        .try_with(|cell| {
            let Ok(mut c) = cell.try_borrow_mut() else {
                return false;
            };
            let mut changed = false;
            c.retain(|_, slot| {
                let before = slot.len();
                slot.retain(|p| {
                    &*p.owner != owner
                        || p.kind != kind
                        || (kind == Kind::Window && p.scope != scope)
                        || Some(p.vm) == keep
                });
                changed |= slot.len() != before;
                !slot.is_empty()
            });
            changed
        })
        .unwrap_or(false);
    c_changed | registries::withdraw_owner(owner, kind, scope, keep)
}

pub fn registries_estimated_bytes(seen_bytes: &mut std::collections::HashSet<usize>, data_bytes: fn(&Data) -> usize) -> usize {
    registries::estimated_bytes(seen_bytes, data_bytes)
}

/// Forgets what plugin `owner`'s `kind` half provided specifically from `vm`, leaving sibling
/// windows' contracts untouched. Returns `true` when at least one contract was removed.
pub fn withdraw_vm(owner: &str, kind: Kind, vm: u64) -> bool {
    let c_changed = CONTRACTS
        .try_with(|cell| {
            let Ok(mut c) = cell.try_borrow_mut() else {
                return false;
            };
            let mut changed = false;
            c.retain(|_, slot| {
                let before = slot.len();
                slot.retain(|p| !(&*p.owner == owner && p.kind == kind && p.vm == vm));
                changed |= slot.len() != before;
                !slot.is_empty()
            });
            changed
        })
        .unwrap_or(false);
    c_changed | registries::withdraw_vm(owner, kind, vm)
}

/// Whether `matches_id(is_registry, id)` holds for any active contract or registry entry owned
/// by `(owner, kind, scope, vm)`.
pub fn any_owned_in_scope(
    owner: &str,
    kind: Kind,
    scope: u64,
    vm: u64,
    mut matches_id: impl FnMut(bool, &str) -> bool,
) -> bool {
    let scope = match kind {
        Kind::App => 0,
        Kind::Window => scope,
    };
    let contract_hit = CONTRACTS.with_borrow(|c| {
        c.iter().any(|(id, slot)| {
            slot.iter()
                .rev()
                .find(|p| p.scope == scope)
                .is_some_and(|p| &*p.owner == owner && p.kind == kind && p.vm == vm)
                && matches_id(false, id)
        })
    });
    contract_hit
        || registries::any_owned_in_scope(owner, kind, scope, vm, |id| matches_id(true, id))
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
        let gen_next = bump_gen();
        let vm = (self.get_vm)();
        let scope = self.scope;
        let kind = self.kind;
        CONTRACTS.with_borrow_mut(|c| {
            let slot = c.entry(id.clone()).or_default();
            // Retain an earlier VM's entry for the same `(scope, owner, kind)` underneath so an
            // aborted reload leaves the restored VM's contract intact once `withdraw_vm` removes
            // the failed VM; successful adoption drops it via `withdraw_owner(..., Some(vm))`.
            slot.retain(|p| {
                p.scope != scope || (p.owner == self.owner && p.kind == kind && p.vm != vm)
            });
            slot.push(Provided {
                owner: self.owner.clone(),
                kind,
                scope,
                vm,
                data,
                fns,
                generation: gen_next,
            });
        });
        (self.hooks.on_change)();
        let handle = ctx.new_object(2);
        let gone = id;
        let owner = self.owner.clone();
        let on_change = self.hooks.on_change;
        method(ctx, handle, contrib_keys::KEY_WITHDRAW.as_str(), move |_, _| {
            let removed = CONTRACTS.with_borrow_mut(|c| {
                let Some(slot) = c.get_mut(&gone) else {
                    return false;
                };
                let before = slot.len();
                slot.retain(|p| {
                    !(p.owner == owner
                        && p.kind == kind
                        && p.scope == scope
                        && p.vm == vm
                        && p.generation == gen_next)
                });
                let changed = slot.len() != before;
                if slot.is_empty() {
                    c.remove(&gone);
                }
                changed
            });
            if removed {
                on_change();
            }
            Ok(Val::UNDEFINED)
        });
        method(ctx, handle, contrib_keys::KEY_REFRESH.as_str(), |_, _| Ok(Val::UNDEFINED));
        Ok(HostHandle::new(handle))
    }

    fn r#use(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<HostHandle<spec::Live>> {
        live(ctx, id, self.scope, self.get_vm.clone(), &self.make_signal, self.hooks)
            .map(HostHandle::new)
    }

    fn summary(
        &self,
        _ctx: &mut HostCtx<'_>,
    ) -> JsResult<Encoded<BTreeMap<String, spec::LiveState>>> {
        let scope = self.scope;
        let ids: Vec<String> = CONTRACTS.with_borrow(|c| c.keys().cloned().collect());
        let caller_vm = (self.get_vm)();
        let out: BTreeMap<String, spec::LiveState> = ids
            .into_iter()
            .filter(|id| live_meta_in(id, scope, Some(caller_vm), self.hooks.is_vm_live).is_some())
            .map(|id| (id, spec::LiveState::Active))
            .collect();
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
    let (half, scope) = match kind {
        Kind::Window => (spec::Half::Window, scope),
        Kind::App => (spec::Half::App, 0),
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
    scope: u64,
    get_vm: Rc<dyn Fn() -> u64>,
    make_signal: &impl Fn(&mut HostCtx<'_>, &str) -> JsResult<Val>,
    hooks: Hooks,
) -> JsResult<Val> {
    let o = ctx.new_object(4);
    let i = id.clone();
    let state_vm = get_vm.clone();
    method(ctx, o, live_keys::KEY_STATE.as_str(), move |ctx, _| {
        (hooks.on_read)(&i);
        let active = live_meta_in(&i, scope, Some(state_vm()), hooks.is_vm_live).is_some();
        Ok(ctx.new_str(if active { "active" } else { "pending" }))
    });
    let i = id.clone();
    let gen_vm = get_vm.clone();
    method(ctx, o, live_keys::KEY_GENERATION.as_str(), move |_, _| {
        (hooks.on_read)(&i);
        let g = live_meta_in(&i, scope, Some(gen_vm()), hooks.is_vm_live).map_or(0, |(g, _)| g);
        Ok(Val::num(g as f64))
    });
    let i = id.clone();
    let cached: RefCell<Option<(u64, u64, JsVal)>> = RefCell::new(None);
    method(ctx, o, live_keys::KEY_GET.as_str(), move |ctx, _| {
        (hooks.on_read)(&i);
        let Some((gen_now, provider_vm)) = live_meta_in(&i, scope, Some(get_vm()), hooks.is_vm_live)
        else {
            cached.borrow_mut().take();
            return Ok(Val::NULL);
        };
        // The `Ref` drops at the end of this statement, before `val` re-enters the VM.
        let hit = cached
            .borrow()
            .as_ref()
            .filter(|(g, vm, _)| *g == gen_now && *vm == provider_vm)
            .map(|(_, _, val)| val.clone());
        if let Some(val) = hit {
            return Ok(val.val(ctx));
        }
        let Some((data, fns)) = CONTRACTS.with_borrow(|c| {
            find_by_gen(c, &i, scope, gen_now, provider_vm).map(|p| (p.data.clone(), p.fns.clone()))
        }) else {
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
                let caller = caller_vm();
                if live_meta_in(&gen_id, scope, Some(caller), hooks.is_vm_live)
                    != Some((gen_now, provider_vm))
                {
                    return Err(ctx.error(&format!("contract {gen_id} changed; use Get() again")));
                }
                let data_args: Vec<Data> = (0..args.len())
                    .map(|idx| Data::from_val(ctx, args.get(idx)))
                    .collect();
                let t0 = (hooks.trace_on)().then(rune::time::Instant::now);
                let trace_args = (hooks.trace_on)().then(|| format!("{data_args:?}"));
                let out = if caller == provider_vm {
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
            *cached.borrow_mut() = Some((gen_now, provider_vm, pin));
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
