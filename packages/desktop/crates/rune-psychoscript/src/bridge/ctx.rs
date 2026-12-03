//! [`HostCtx`]: single-lifetime, `#![forbid(unsafe_code)]` facade over `psychoscript::HostCtx<'a>`.
//!
//! Uses a private lifetime-erased `dyn RawHost` inside a `RefCell` so all read methods work on
//! `&HostCtx<'_>` and callers never see the invariant VM lifetime `'a`.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use super::raw::RawHost;
use super::store::{self, Key, LocalDirectFn};
use super::{DirectArgs, FnHandle, SlotKind, Val, ValHandle};

/// Active host execution context inside a PsychoScript session entry or host callback.
pub struct HostCtx<'a> {
    raw: RefCell<&'a mut dyn RawHost>,
    vm_id: u64,
}

impl<'a> HostCtx<'a> {
    pub(crate) fn new(raw: &'a mut dyn RawHost, vm_id: u64) -> Self {
        HostCtx {
            raw: RefCell::new(raw),
            vm_id,
        }
    }

    pub(crate) fn reborrow(&mut self) -> HostCtx<'_> {
        HostCtx {
            raw: RefCell::new(*self.raw.get_mut()),
            vm_id: self.vm_id,
        }
    }

    /// Whether a fatal VM condition (e.g. slice/memory limit) was observed during this call frame.
    #[inline]
    pub fn is_fatal(&self) -> bool {
        self.raw.borrow().is_fatal()
    }

    // ---- Type & value inspection --------------------------------------------------------------

    #[inline]
    pub fn type_name(&self, v: Val) -> &'static str {
        match v {
            Val::Undefined => "undefined",
            Val::Null => "null",
            Val::Bool(_) => "boolean",
            Val::Num(_) => "number",
            Val::Slot(_, _, SlotKind::Str) => "string",
            Val::Slot(_, _, SlotKind::Function) => "function",
            Val::Slot(_, _, SlotKind::Object | SlotKind::Array | SlotKind::Bytes) => "object",
            Val::Slot(_, _, SlotKind::Other) => self.raw.borrow().type_of_other(v),
        }
    }

    #[inline]
    pub fn type_of(&self, v: Val) -> &'static str {
        self.type_name(v)
    }

    #[inline]
    pub fn is_str(&self, v: Val) -> bool {
        v.is_str()
    }

    #[inline]
    pub fn is_object(&self, v: Val) -> bool {
        matches!(
            v,
            Val::Slot(_, _, SlotKind::Object | SlotKind::Array | SlotKind::Bytes)
        )
    }

    #[inline]
    pub fn is_plain_object(&self, v: Val) -> bool {
        matches!(v, Val::Slot(_, _, SlotKind::Object))
    }

    #[inline]
    pub fn is_array(&self, v: Val) -> bool {
        matches!(v, Val::Slot(_, _, SlotKind::Array))
    }

    #[inline]
    pub fn is_fn(&self, v: Val) -> bool {
        matches!(v, Val::Slot(_, _, SlotKind::Function))
    }

    #[inline]
    pub fn is_function(&self, v: Val) -> bool {
        self.is_fn(v)
    }

    #[inline]
    pub fn is_bytes(&self, v: Val) -> bool {
        matches!(v, Val::Slot(_, _, SlotKind::Bytes))
    }

    #[inline]
    pub fn as_str(&self, v: Val) -> Option<String> {
        if !v.is_str() {
            return None;
        }
        self.raw.borrow().text(v)
    }

    #[inline]
    pub fn to_string_lossy(&self, v: Val) -> Option<String> {
        self.as_str(v)
    }

    #[inline]
    pub fn as_bytes(&self, v: Val) -> Option<Vec<u8>> {
        if !self.is_bytes(v) {
            return None;
        }
        self.raw.borrow().bytes_copy(v)
    }

    pub fn format_val(&self, v: Val) -> String {
        match v {
            Val::Undefined => "undefined".to_owned(),
            Val::Null => "null".to_owned(),
            Val::Bool(true) => "true".to_owned(),
            Val::Bool(false) => "false".to_owned(),
            Val::Num(n) => {
                if n.is_nan() {
                    "NaN".to_owned()
                } else if n.is_infinite() {
                    if n.is_sign_positive() {
                        "Infinity".to_owned()
                    } else {
                        "-Infinity".to_owned()
                    }
                } else if n == 0.0 {
                    "0".to_owned()
                } else if n.fract() == 0.0 && n.abs() < 1e15 {
                    format!("{}", n as i64)
                } else {
                    n.to_string()
                }
            }
            Val::Slot(_, _, SlotKind::Str) => self.raw.borrow().text(v).unwrap_or_default(),
            Val::Slot(_, _, _) => self.raw.borrow_mut().format_obj(v),
        }
    }

    pub fn obj_is_frozen(&self, v: Val) -> bool {
        if !v.is_obj_ref() {
            return false;
        }
        self.raw.borrow_mut().obj_is_frozen(v)
    }

    pub fn obj_id(&self, v: Val) -> Option<u32> {
        if !v.is_obj_ref() {
            return None;
        }
        self.raw.borrow_mut().obj_id(v)
    }

    // ---- Constructors -------------------------------------------------------------------------

    #[inline]
    pub fn new_str(&mut self, s: &str) -> Val {
        self.raw.borrow_mut().new_str(s)
    }

    #[inline]
    pub fn new_object(&mut self, _capacity: usize) -> Val {
        self.raw.borrow_mut().new_object()
    }

    pub fn new_object_with(&mut self, fields: &[(Key, Val)]) -> Val {
        let obj = self.raw.borrow_mut().new_object();
        for &(k, v) in fields {
            self.raw.borrow_mut().obj_set(obj, k.as_str(), v);
        }
        obj
    }

    #[inline]
    pub fn new_array(&mut self, _capacity: usize) -> Val {
        self.raw.borrow_mut().new_array()
    }

    #[inline]
    pub fn new_bytes(&mut self, bytes: &[u8]) -> Val {
        self.raw.borrow_mut().new_bytes(bytes)
    }

    #[inline]
    pub fn error(&mut self, msg: &str) -> Val {
        self.raw.borrow_mut().error(msg)
    }

    #[inline]
    pub fn type_error(&mut self, msg: &str) -> Val {
        self.raw.borrow_mut().type_error(msg)
    }

    // ---- Objects & Arrays ---------------------------------------------------------------------

    #[inline]
    pub fn key(&mut self, name: &str) -> Key {
        Key::intern(name)
    }

    #[inline]
    pub fn key_name(&self, key: Key) -> &'static str {
        key.as_str()
    }

    #[inline]
    pub fn obj_get(&self, o: Val, key: Key) -> Option<Val> {
        if !o.is_obj_ref() {
            return None;
        }
        self.raw.borrow_mut().obj_get(o, key.as_str())
    }

    #[inline]
    pub fn obj_get_str(&self, o: Val, name: &str) -> Option<Val> {
        if !o.is_obj_ref() {
            return None;
        }
        self.raw.borrow_mut().obj_get(o, name)
    }

    #[inline]
    pub fn obj_get_f64(&self, o: Val, key: Key) -> Option<f64> {
        self.obj_get(o, key).and_then(Val::as_f64)
    }

    #[inline]
    pub fn obj_set(&mut self, o: Val, key: Key, val: Val) {
        if o.is_obj_ref() {
            self.raw.borrow_mut().obj_set(o, key.as_str(), val);
        }
    }

    #[inline]
    pub fn obj_set_str(&mut self, o: Val, name: &str, val: Val) {
        if o.is_obj_ref() {
            self.raw.borrow_mut().obj_set(o, name, val);
        }
    }

    #[inline]
    pub fn obj_push_new(&mut self, o: Val, key: Key, val: Val) {
        self.obj_set(o, key, val);
    }

    /// Iterates own enumerable properties of `o` safely without interning or leaking keys.
    pub fn obj_for_each(&self, o: Val, mut f: impl FnMut(&str, Val)) {
        if !o.is_obj_ref() {
            return;
        }
        let entries = self.raw.borrow_mut().obj_entries(o);
        for (name, val) in entries {
            f(&name, val);
        }
    }

    /// Iterates own enumerable properties of `o`, looking up already-interned [`Key`]s read-only
    /// (never allocating or leaking dynamic keys).
    pub fn obj_for_each_key(&self, o: Val, mut f: impl FnMut(Option<Key>, &str, Val)) {
        if !o.is_obj_ref() {
            return;
        }
        let entries = self.raw.borrow_mut().obj_entries(o);
        for (name, val) in entries {
            let key = Key::lookup(&name);
            f(key, &name, val);
        }
    }

    #[inline]
    pub fn array_len(&self, a: Val) -> Option<usize> {
        if !self.is_array(a) {
            return None;
        }
        self.raw.borrow_mut().array_len(a)
    }

    #[inline]
    pub fn array_get(&self, a: Val, index: usize) -> Option<Val> {
        if !self.is_array(a) {
            return None;
        }
        self.raw.borrow_mut().array_get(a, index)
    }

    #[inline]
    pub fn array_push(&mut self, a: Val, item: Val) {
        if self.is_array(a) {
            self.raw.borrow_mut().array_push(a, item);
        }
    }

    pub fn array_for_each(&self, a: Val, mut f: impl FnMut(usize, Val)) {
        let Some(len) = self.array_len(a) else {
            return;
        };
        let mut items = Vec::with_capacity(len);
        for i in 0..len {
            items.push(self.array_get(a, i).unwrap_or(Val::Undefined));
        }
        for (i, item) in items.into_iter().enumerate() {
            f(i, item);
        }
    }

    // ---- Globals ------------------------------------------------------------------------------

    #[inline]
    pub fn set_global(&mut self, name: &str, val: Val) {
        self.raw.borrow_mut().set_global(name, val);
    }

    #[inline]
    pub fn get_global(&self, name: &str) -> Option<Val> {
        self.raw.borrow_mut().get_global(name)
    }

    #[inline]
    pub fn get_global_by_key(&self, key: Key) -> Option<Val> {
        self.get_global(key.as_str())
    }

    // ---- Functions & Pinning ------------------------------------------------------------------

    /// Creates a thread-local direct JS function (no `Send` requirement).
    pub fn new_local_fn(
        &mut self,
        _name: &str,
        f: impl Fn(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val> + 'static,
    ) -> Val {
        let fn_id = store::add_local_fn(self.vm_id, Rc::new(f) as Rc<LocalDirectFn>);
        self.raw.borrow_mut().wrap_local_fn(fn_id)
    }

    /// Creates a one-shot thread-local direct JS function whose closure slot is automatically
    /// returned to the VM's free-list after its first invocation.
    pub fn new_once_local_fn(
        &mut self,
        _name: &str,
        f: impl FnOnce(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val> + 'static,
    ) -> Val {
        let vm_id = self.vm_id;
        let cell = RefCell::new(Some(f));
        let slot_cell = Rc::new(std::cell::Cell::new(u32::MAX));
        let slot_ref = slot_cell.clone();
        let fn_id = store::add_local_fn(
            vm_id,
            Rc::new(move |ctx: &mut HostCtx<'_>, args: DirectArgs<'_>| {
                let id = slot_ref.get();
                if id != u32::MAX {
                    store::release_local_fn(vm_id, id);
                }
                match cell.borrow_mut().take() {
                    Some(cb) => cb(ctx, args),
                    None => Ok(Val::Undefined),
                }
            }) as Rc<LocalDirectFn>,
        );
        slot_cell.set(fn_id);
        self.raw.borrow_mut().wrap_local_fn(fn_id)
    }

    /// Releases a previously allocated local function slot back to the VM's free-list.
    #[inline]
    pub fn release_local_fn(&self, fn_id: u32) {
        store::release_local_fn(self.vm_id, fn_id);
    }

    #[inline]
    pub fn call_fn_val(&mut self, f: Val, this: Val, args: &[Val]) -> Result<Val, Val> {
        self.raw.borrow_mut().call_fn_val(f, this, args)
    }

    #[inline]
    pub fn pin_val(&mut self, v: Val) -> ValHandle {
        self.raw.borrow_mut().pin_val(v)
    }

    #[inline]
    pub fn pin_fn(&mut self, v: Val) -> Option<FnHandle> {
        if !self.is_fn(v) {
            return None;
        }
        let h = self.raw.borrow_mut().pin_val(v);
        Some(FnHandle {
            vm_id: h.vm_id,
            pin_id: h.pin_id,
        })
    }

    #[inline]
    pub fn get_val(&self, h: ValHandle) -> Val {
        if h.vm_id != self.vm_id {
            return Val::Undefined;
        }
        self.raw.borrow_mut().get_val(h.pin_id)
    }

    #[inline]
    pub fn get_fn(&self, h: FnHandle) -> Val {
        if h.vm_id != self.vm_id {
            return Val::Undefined;
        }
        self.raw.borrow_mut().get_val(h.pin_id)
    }

    #[inline]
    pub fn unpin_val(&mut self, h: ValHandle) {
        if h.vm_id == self.vm_id {
            self.raw.borrow_mut().unpin_slot(h.pin_id);
        }
    }

    #[inline]
    pub fn unpin_fn(&mut self, h: FnHandle) {
        if h.vm_id == self.vm_id {
            self.raw.borrow_mut().unpin_slot(h.pin_id);
        }
    }

    #[inline]
    pub fn unpin_slot(&mut self, pin_id: u64) {
        self.raw.borrow_mut().unpin_slot(pin_id);
    }

    // ---- Modules ------------------------------------------------------------------------------

    #[inline]
    pub fn eval_compiled(&mut self, module: &psychoscript::CompiledModule) -> Result<Val, Val> {
        self.raw.borrow_mut().eval_compiled(module)
    }

    #[inline]
    pub fn eval_module(&mut self, source: &str, name: &str) -> Result<Val, Val> {
        self.raw.borrow_mut().eval_module(source, name)
    }

    // ---- User data ----------------------------------------------------------------------------

    #[inline]
    pub fn set_user_data<T: Any + 'static>(&mut self, data: T) {
        store::set_user_data(self.vm_id, data);
    }

    #[inline]
    pub fn get_user_data<T: Any + Clone + 'static>(&self) -> Option<T> {
        store::get_user_data(self.vm_id)
    }

    #[inline]
    pub fn with_user_data<T: Any + 'static, R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        store::with_user_data(self.vm_id, f)
    }

    #[inline]
    pub fn with_user_data_mut<T: Any + 'static, R>(
        &mut self,
        f: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        store::with_user_data_mut(self.vm_id, f)
    }
}