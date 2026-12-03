//! Thread-local VM closure / user-data registry, lock-free `Key(&'static str)` interner,
//! active-VM isolation guard, per-VM secret token verification, cached `Runtime`s, and the
//! two `Send + Sync` `HostFunction::direct` trampolines (`__rune_enter`, `__rune_host`).

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock, RwLock};

use rustc_hash::{FxHashMap, FxHashSet};

use super::ctx::HostCtx;
use super::raw::RawCtx;
use super::{DirectArgs, Val};

const BRIDGE_PRELUDE: &str = include_str!("prelude.js");

/// Hard upper bound on host-interned static property keys so unbounded dynamic keys can never leak.
const MAX_INTERNED_KEYS: usize = 4096;

// ---- Lock-free interned property Key ----------------------------------------------------------

/// Interned JS property key (`Copy`, lock-free `&'static str` access).
///
/// Only host-known static property names should be interned via [`Key::intern`]. Dynamic or
/// untrusted JS object keys should use `obj_get_str` / `obj_set_str` or [`Key::lookup`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key(&'static str);

fn keys() -> &'static RwLock<FxHashSet<&'static str>> {
    static KEYS: OnceLock<RwLock<FxHashSet<&'static str>>> = OnceLock::new();
    KEYS.get_or_init(|| RwLock::new(FxHashSet::default()))
}

impl Key {
    /// Interns a host-known property `name` and returns its compact [`Key`].
    pub fn intern(name: &str) -> Self {
        if let Ok(read) = keys().read()
            && let Some(&existing) = read.get(name)
        {
            return Key(existing);
        }
        let mut write = keys().write().unwrap_or_else(|e| e.into_inner());
        if let Some(&existing) = write.get(name) {
            return Key(existing);
        }
        debug_assert!(
            write.len() < MAX_INTERNED_KEYS,
            "Key::intern exceeded {MAX_INTERNED_KEYS} keys (avoid interning dynamic keys; last: {name:?})"
        );
        let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
        write.insert(leaked);
        Key(leaked)
    }

    /// Read-only lookup for an already-interned [`Key`] without ever allocating or leaking.
    #[inline]
    pub fn lookup(name: &str) -> Option<Self> {
        let read = keys().read().ok()?;
        read.get(name).copied().map(Key)
    }

    /// Returns the static string name for this key without locking.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

// ---- Per-VM thread-local store & active VM isolation ------------------------------------------

pub(crate) type LocalDirectFn =
    dyn Fn(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val> + 'static;

struct VmStore {
    secret: String,
    local_fns: RefCell<Vec<Option<Rc<LocalDirectFn>>>>,
    free_fns: RefCell<Vec<u32>>,
    user_data: RefCell<FxHashMap<TypeId, Box<dyn Any>>>,
}

type EnterFn = Box<dyn FnOnce(&mut HostCtx<'_>) + 'static>;

thread_local! {
    static ACTIVE_VM: Cell<u64> = const { Cell::new(0) };
    static VM_STORES: RefCell<FxHashMap<u64, Rc<VmStore>>> = RefCell::new(FxHashMap::default());
    static ENTER_STACK: RefCell<Vec<(u64, u64, EnterFn)>> = const { RefCell::new(Vec::new()) };
    static NEXT_ENTER_ID: Cell<u64> = const { Cell::new(1) };
}

/// RAII guard binding the calling thread's `ACTIVE_VM` to `vm_id` for the duration of a session call.
pub(crate) struct ActiveVmGuard(u64);

impl Drop for ActiveVmGuard {
    fn drop(&mut self) {
        let prev = self.0;
        let _ = ACTIVE_VM.try_with(|cell| cell.set(prev));
    }
}

pub(crate) fn enter_active_vm(vm_id: u64) -> ActiveVmGuard {
    let prev = ACTIVE_VM.try_with(|cell| cell.replace(vm_id)).unwrap_or(0);
    ActiveVmGuard(prev)
}

fn active_vm() -> u64 {
    ACTIVE_VM.try_with(Cell::get).unwrap_or(0)
}

fn make_vm_secret(vm_id: u64) -> String {
    let s1 = RandomState::new();
    let s2 = RandomState::new();
    let mut h1 = s1.build_hasher();
    h1.write_u64(vm_id);
    h1.write_u64(0x9e37_79b9_7f4a_7c15);
    let mut h2 = s2.build_hasher();
    h2.write_u64(vm_id.wrapping_mul(0xbf58_476d_1ce4_e5b9));
    h2.write_u64(h1.finish());
    format!("{:016x}{:016x}", h1.finish(), h2.finish())
}

pub(crate) fn register_vm(vm_id: u64) -> String {
    let secret = make_vm_secret(vm_id);
    let store = Rc::new(VmStore {
        secret: secret.clone(),
        local_fns: RefCell::new(Vec::new()),
        free_fns: RefCell::new(Vec::new()),
        user_data: RefCell::new(FxHashMap::default()),
    });
    let _ = VM_STORES.try_with(|stores| {
        stores.borrow_mut().insert(vm_id, store);
    });
    secret
}

pub(crate) fn unregister_vm(vm_id: u64) {
    let removed = VM_STORES
        .try_with(|stores| stores.borrow_mut().remove(&vm_id))
        .ok()
        .flatten();
    drop(removed);
}

fn vm_store(vm_id: u64) -> Option<Rc<VmStore>> {
    VM_STORES
        .try_with(|stores| stores.borrow().get(&vm_id).cloned())
        .ok()
        .flatten()
}

fn verify_secret(vm_id: u64, token: &str) -> bool {
    let Some(store) = vm_store(vm_id) else {
        return false;
    };
    store.secret == token
}

pub(crate) fn add_local_fn(vm_id: u64, f: Rc<LocalDirectFn>) -> u32 {
    let Some(store) = vm_store(vm_id) else {
        return u32::MAX;
    };
    let mut list = store.local_fns.borrow_mut();
    if let Some(reused) = store.free_fns.borrow_mut().pop()
        && let Some(slot) = list.get_mut(reused as usize)
    {
        *slot = Some(f);
        return reused;
    }
    let id = list.len() as u32;
    list.push(Some(f));
    id
}

pub(crate) fn release_local_fn(vm_id: u64, fn_id: u32) {
    let Some(store) = vm_store(vm_id) else {
        return;
    };
    let old = {
        let mut list = store.local_fns.borrow_mut();
        let Some(slot) = list.get_mut(fn_id as usize) else {
            return;
        };
        let taken = slot.take();
        if taken.is_some() {
            store.free_fns.borrow_mut().push(fn_id);
        }
        taken
    };
    drop(old);
}

fn get_local_fn(vm_id: u64, fn_id: u32) -> Option<Rc<LocalDirectFn>> {
    let store = vm_store(vm_id)?;
    let list = store.local_fns.borrow();
    list.get(fn_id as usize)?.clone()
}

pub(crate) fn set_user_data<T: Any + 'static>(vm_id: u64, data: T) {
    let Some(store) = vm_store(vm_id) else {
        return;
    };
    let old = store
        .user_data
        .borrow_mut()
        .insert(TypeId::of::<T>(), Box::new(data));
    drop(old);
}

pub(crate) fn get_user_data<T: Any + Clone + 'static>(vm_id: u64) -> Option<T> {
    let store = vm_store(vm_id)?;
    let map = store.user_data.borrow();
    map.get(&TypeId::of::<T>())
        .and_then(|b| b.downcast_ref::<T>())
        .cloned()
}

pub(crate) fn with_user_data<T: Any + 'static, R>(
    vm_id: u64,
    f: impl FnOnce(&T) -> R,
) -> Option<R> {
    let store = vm_store(vm_id)?;
    let map = store.user_data.borrow();
    let item = map.get(&TypeId::of::<T>())?.downcast_ref::<T>()?;
    Some(f(item))
}

pub(crate) fn with_user_data_mut<T: Any + 'static, R>(
    vm_id: u64,
    f: impl FnOnce(&mut T) -> R,
) -> Option<R> {
    let store = vm_store(vm_id)?;
    let mut map = store.user_data.borrow_mut();
    let item = map.get_mut(&TypeId::of::<T>())?.downcast_mut::<T>()?;
    Some(f(item))
}

// ---- Scoped entry callback stack --------------------------------------------------------------

pub(crate) struct EnterGuard(u64);

impl Drop for EnterGuard {
    fn drop(&mut self) {
        let id = self.0;
        let _ = ENTER_STACK.try_with(|stack| {
            let mut s = stack.borrow_mut();
            if let Some(pos) = s.iter().rposition(|(eid, _, _)| *eid == id) {
                let (_, _, cb) = s.remove(pos);
                drop(s);
                drop(cb);
            }
        });
    }
}

pub(crate) fn push_enter(vm_id: u64, cb: EnterFn) -> EnterGuard {
    let id = NEXT_ENTER_ID
        .try_with(|c| {
            let next = c.get().wrapping_add(1).max(1);
            c.set(next);
            next
        })
        .unwrap_or(1);
    let _ = ENTER_STACK.try_with(|stack| {
        stack.borrow_mut().push((id, vm_id, cb));
    });
    EnterGuard(id)
}

fn pop_enter_for(vm_id: u64) -> Option<EnterFn> {
    ENTER_STACK
        .try_with(|stack| {
            let mut s = stack.borrow_mut();
            let pos = s.iter().rposition(|(_, vid, _)| *vid == vm_id)?;
            Some(s.remove(pos).2)
        })
        .ok()
        .flatten()
}

// ---- Cached Runtime & Precompiled Bridge Prelude ----------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LimitsKey {
    timeout_ms: Option<u64>,
    max_output_bytes: Option<usize>,
    max_heap_bytes: Option<u64>,
    max_value_depth: Option<usize>,
    max_source_bytes: Option<usize>,
    slice_ms: Option<u64>,
    clock_thread_cpu: bool,
}

impl From<psychoscript::Limits> for LimitsKey {
    fn from(l: psychoscript::Limits) -> Self {
        LimitsKey {
            timeout_ms: l.timeout_ms,
            max_output_bytes: l.max_output_bytes,
            max_heap_bytes: l.max_heap_bytes,
            max_value_depth: l.max_value_depth,
            max_source_bytes: l.max_source_bytes,
            slice_ms: l.slice_ms,
            clock_thread_cpu: l.clock == psychoscript::Clock::ThreadCpu,
        }
    }
}

pub(crate) fn cached_runtime(limits: psychoscript::Limits) -> psychoscript::Runtime {
    static CACHE: OnceLock<Mutex<FxHashMap<LimitsKey, psychoscript::Runtime>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(FxHashMap::default()));
    let key = LimitsKey::from(limits);
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(rt) = map.get(&key) {
        return rt.clone();
    }
    let rt = psychoscript::Runtime::make()
        .limits(limits)
        .globals(|_run| {
            [
                (
                    "__rune_enter",
                    psychoscript::HostValue::Function(psychoscript::HostFunction::direct(
                        enter_trampoline,
                    )),
                ),
                (
                    "__rune_host",
                    psychoscript::HostValue::Function(psychoscript::HostFunction::direct(
                        host_trampoline,
                    )),
                ),
                ("task", psychoscript::HostValue::Object(Vec::new())),
                ("console", psychoscript::HostValue::Object(Vec::new())),
            ]
        });
    map.insert(key, rt.clone());
    rt
}

pub(crate) fn bridge_prelude_code() -> psychoscript::Code<'static> {
    static COMPILED: OnceLock<Option<psychoscript::Compiled>> = OnceLock::new();
    match COMPILED
        .get_or_init(|| psychoscript::Runtime::make().compile(BRIDGE_PRELUDE).ok())
        .as_ref()
    {
        Some(c) => psychoscript::Code::Compiled(c),
        None => psychoscript::Code::Source(BRIDGE_PRELUDE),
    }
}

// ---- Direct HostFunction trampolines (authenticated against ACTIVE_VM + per-VM secret) --------

fn enter_trampoline<'a>(
    inner: &mut psychoscript::HostCtx<'a>,
    args: psychoscript::Args<'a>,
) -> Result<psychoscript::Val<'a>, psychoscript::Val<'a>> {
    let vm_id = active_vm();
    if vm_id == 0 {
        return Err(inner.type_error("unauthorized bridge entry"));
    }
    let ok = inner
        .text(args.get(0))
        .is_some_and(|tok| verify_secret(vm_id, &tok));
    if !ok {
        return Err(inner.type_error("unauthorized bridge entry"));
    }
    let helpers = args.get(1);
    let Some(cb) = pop_enter_for(vm_id) else {
        return Ok(psychoscript::Val::undefined());
    };
    let mut raw = RawCtx::new(inner, vm_id, helpers);
    let mut ctx = HostCtx::new(&mut raw, vm_id);
    cb(&mut ctx);
    Ok(psychoscript::Val::undefined())
}

fn host_trampoline<'a>(
    inner: &mut psychoscript::HostCtx<'a>,
    args: psychoscript::Args<'a>,
) -> Result<psychoscript::Val<'a>, psychoscript::Val<'a>> {
    let vm_id = active_vm();
    if vm_id == 0 {
        return Err(inner.type_error("unauthorized host call"));
    }
    let ok = inner
        .text(args.get(0))
        .is_some_and(|tok| verify_secret(vm_id, &tok));
    if !ok {
        return Err(inner.type_error("unauthorized host call"));
    }
    let fn_id = args.get(1).as_f64().unwrap_or(-1.0);
    if !fn_id.is_finite() || fn_id < 0.0 || fn_id > u32::MAX as f64 {
        return Err(inner.error("invalid host function id"));
    }
    let fn_id = fn_id as u32;
    let this_inner = args.get(2);
    let helpers = args.get(3);
    let Some(func) = get_local_fn(vm_id, fn_id) else {
        return Err(inner.error("host function belongs to a closed VM"));
    };
    let mut raw = RawCtx::new(inner, vm_id, helpers);
    let this_val = raw.intern(this_inner);
    let arg_count = args.len().saturating_sub(4);
    let mut arg_vals = Vec::with_capacity(arg_count);
    for i in 0..arg_count {
        arg_vals.push(raw.intern(args.get(4 + i)));
    }
    let result = {
        let mut ctx = HostCtx::new(&mut raw, vm_id);
        func(&mut ctx, DirectArgs::new(this_val, &arg_vals))
    };
    match result {
        Ok(v) => Ok(raw.to_inner(v)),
        Err(e) => Err(raw.to_inner(e)),
    }
}