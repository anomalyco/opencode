//! Safe (`#![forbid(unsafe_code)]`) adapter over upstream `psychoscript::Session<'a>` and
//! `psychoscript::HostCtx<'a>`, providing copyable lifetime-free [`Val`] / [`Key`] / [`ValHandle`]
//! / [`FnHandle`] handles, thread-local non-`Send` host closures, and single-entry [`Session::with_ctx`].

mod ctx;
mod raw;
mod store;

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

pub use ctx::HostCtx;
pub use store::Key;

static NEXT_VM_ID: AtomicU64 = AtomicU64::new(1);

/// Classification of a heap-backed [`Val::Slot`] captured at intern time (O(1) tag check).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    Str,
    Object,
    Array,
    Function,
    Bytes,
    Other,
}

/// A live JS value valid within the active [`HostCtx`] call frame.
///
/// Heap-backed values carry `(frame_gen, slot_index, SlotKind)` so stale values can never alias
/// another call frame's slots.
#[derive(Clone, Copy, Debug)]
pub enum Val {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Slot(u32, u32, SlotKind),
}

impl Val {
    pub const UNDEFINED: Val = Val::Undefined;
    pub const NULL: Val = Val::Null;

    #[inline]
    pub const fn bool(b: bool) -> Self {
        Val::Bool(b)
    }

    #[inline]
    pub const fn num(n: f64) -> Self {
        Val::Num(n)
    }

    #[inline]
    pub const fn is_undefined(self) -> bool {
        matches!(self, Val::Undefined)
    }

    #[inline]
    pub const fn is_null(self) -> bool {
        matches!(self, Val::Null)
    }

    #[inline]
    pub const fn is_nullish(self) -> bool {
        matches!(self, Val::Undefined | Val::Null)
    }

    #[inline]
    pub const fn is_str(self) -> bool {
        matches!(self, Val::Slot(_, _, SlotKind::Str))
    }

    #[inline]
    pub const fn is_obj_ref(self) -> bool {
        matches!(
            self,
            Val::Slot(
                _,
                _,
                SlotKind::Object | SlotKind::Array | SlotKind::Function | SlotKind::Bytes
            )
        )
    }

    #[inline]
    pub const fn as_bool(self) -> Option<bool> {
        match self {
            Val::Bool(b) => Some(b),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_f64(self) -> Option<f64> {
        match self {
            Val::Num(n) => Some(n),
            _ => None,
        }
    }

    #[inline]
    pub fn as_i64(self) -> Option<i64> {
        let n = self.as_f64()?;
        if n.is_finite()
            && n.fract() == 0.0
            && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&n)
        {
            Some(n as i64)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_u32(self) -> Option<u32> {
        let n = self.as_f64()?;
        if n.is_finite() && n.fract() == 0.0 && n >= 0.0 && n <= u32::MAX as f64 {
            Some(n as u32)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_i32(self) -> Option<i32> {
        let n = self.as_f64()?;
        if n.is_finite() && n.fract() == 0.0 && n >= i32::MIN as f64 && n <= i32::MAX as f64 {
            Some(n as i32)
        } else {
            None
        }
    }
}

impl From<bool> for Val {
    #[inline]
    fn from(b: bool) -> Self {
        Val::Bool(b)
    }
}

impl From<f64> for Val {
    #[inline]
    fn from(n: f64) -> Self {
        Val::Num(n)
    }
}

impl From<i32> for Val {
    #[inline]
    fn from(n: i32) -> Self {
        Val::Num(n as f64)
    }
}

impl From<u32> for Val {
    #[inline]
    fn from(n: u32) -> Self {
        Val::Num(n as f64)
    }
}

impl From<i64> for Val {
    #[inline]
    fn from(n: i64) -> Self {
        Val::Num(n as f64)
    }
}

impl From<u64> for Val {
    #[inline]
    fn from(n: u64) -> Self {
        Val::Num(n as f64)
    }
}

impl From<usize> for Val {
    #[inline]
    fn from(n: usize) -> Self {
        Val::Num(n as f64)
    }
}

/// A GC-rooted handle to any JS value pinned in a [`Session`]'s private pin map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ValHandle {
    pub(crate) vm_id: u64,
    pub(crate) pin_id: u64,
}

impl ValHandle {
    #[inline]
    pub const fn raw(self) -> u64 {
        self.pin_id
    }
}

/// A GC-rooted handle to a callable JS function pinned in a [`Session`]'s private pin map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FnHandle {
    pub(crate) vm_id: u64,
    pub(crate) pin_id: u64,
}

impl FnHandle {
    #[inline]
    pub const fn raw(self) -> u64 {
        self.pin_id
    }
}

/// Receiver and argument slice passed to a local direct host function.
#[derive(Clone, Copy)]
pub struct DirectArgs<'a> {
    this: Val,
    args: &'a [Val],
}

impl<'a> DirectArgs<'a> {
    #[inline]
    pub(crate) fn new(this: Val, args: &'a [Val]) -> Self {
        DirectArgs { this, args }
    }

    #[inline]
    pub fn this(&self) -> Val {
        self.this
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.args.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.args.is_empty()
    }

    #[inline]
    pub fn get(&self, index: usize) -> Val {
        self.args.get(index).copied().unwrap_or(Val::UNDEFINED)
    }
}

/// A long-lived PsychoScript VM session with per-VM thread-local closure & user-data storage.
pub struct Session {
    inner: psychoscript::Session,
    vm_id: u64,
    unhandled: Vec<String>,
}

impl Session {
    /// Starts a fresh session with `limits`, reusing a cached `&'static psychoscript::Runtime`
    /// and precompiled bridge prelude.
    pub fn start(limits: psychoscript::Limits) -> Result<Self, psychoscript::Diagnostic> {
        let vm_id = NEXT_VM_ID.fetch_add(1, Ordering::Relaxed);
        let secret = store::register_vm(vm_id);
        let rt = store::cached_runtime(limits);
        let opts = psychoscript::ProgramOptions::new().run_id(vm_id.to_string());
        let (mut inner, outcome) = {
            let _active = store::enter_active_vm(vm_id);
            rt.session(store::bridge_prelude_code(), &opts)
        };
        if let Err(diag) = outcome.result {
            store::unregister_vm(vm_id);
            return Err(diag);
        }
        let init_outcome = {
            let _active = store::enter_active_vm(vm_id);
            inner.call("__init", &[psychoscript::Data::from(secret)])
        };
        if let Err(diag) = init_outcome.result {
            store::unregister_vm(vm_id);
            return Err(diag);
        }
        Ok(Session {
            inner,
            vm_id,
            unhandled: Vec::new(),
        })
    }

    /// Enters the session synchronously on the calling thread and runs `f` with a live [`HostCtx`].
    ///
    /// Microtasks spawned during `f` are drained before returning, unhandled rejections are
    /// recorded for [`Session::take_unhandled_rejections`], and idle GC runs automatically.
    pub fn with_ctx<R: 'static>(
        &mut self,
        f: impl FnOnce(&mut HostCtx<'_>) -> R + 'static,
    ) -> Result<R, psychoscript::Diagnostic> {
        let slot: Rc<RefCell<Option<R>>> = Rc::new(RefCell::new(None));
        let out = slot.clone();
        let _guard = store::push_enter(
            self.vm_id,
            Box::new(move |ctx| {
                *out.borrow_mut() = Some(f(ctx));
            }),
        );
        let outcome = {
            let _active = store::enter_active_vm(self.vm_id);
            self.inner.call("__enter", &[])
        };
        drop(_guard);
        for w in &outcome.warnings {
            self.unhandled.push(w.message_lossy());
        }
        if let Err(diag) = outcome.result {
            return Err(diag);
        }
        slot.borrow_mut().take().ok_or_else(|| psychoscript::Diagnostic {
            kind: psychoscript::DiagnosticKind::ExecutionFailure,
            message: "session entry did not invoke host callback".into(),
            location: None,
            suggestions: Vec::new(),
        })
    }

    /// Evaluates a precompiled [`psychoscript::CompiledModule`] directly in this session.
    pub fn eval_compiled(
        &mut self,
        module: &psychoscript::CompiledModule,
    ) -> psychoscript::Outcome {
        let outcome = {
            let _active = store::enter_active_vm(self.vm_id);
            self.inner.eval_compiled(module)
        };
        for w in &outcome.warnings {
            self.unhandled.push(w.message_lossy());
        }
        outcome
    }

    /// Compiles and evaluates a named module directly in this session.
    pub fn eval_module(&mut self, source: &str, name: &str) -> psychoscript::Outcome {
        let outcome = {
            let _active = store::enter_active_vm(self.vm_id);
            self.inner.eval_module(source, name)
        };
        for w in &outcome.warnings {
            self.unhandled.push(w.message_lossy());
        }
        outcome
    }

    /// Releases a batch of pinned slot ids in a single session call.
    pub fn unpin_slots(&mut self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        let args: Vec<psychoscript::Data> = ids
            .iter()
            .map(|&id| psychoscript::Data::from(psychoscript::Json::from(id)))
            .collect();
        let _active = store::enter_active_vm(self.vm_id);
        let _ = self.inner.call("__unpin", &args);
    }

    /// Releases a single pinned slot id.
    pub fn unpin_slot(&mut self, pin_id: u64) {
        self.unpin_slots(&[pin_id]);
    }

    /// Releases a pinned [`ValHandle`].
    pub fn unpin_val(&mut self, h: ValHandle) {
        if h.vm_id == self.vm_id {
            self.unpin_slot(h.pin_id);
        }
    }

    /// Releases a pinned [`FnHandle`].
    pub fn unpin_fn(&mut self, h: FnHandle) {
        if h.vm_id == self.vm_id {
            self.unpin_slot(h.pin_id);
        }
    }

    /// Stores typed per-VM host state without entering JS.
    pub fn set_user_data<T: Any + 'static>(&self, data: T) {
        store::set_user_data(self.vm_id, data);
    }

    /// Clones typed per-VM host state without entering JS.
    pub fn get_user_data<T: Any + Clone + 'static>(&self) -> Option<T> {
        store::get_user_data(self.vm_id)
    }

    /// Borrows typed per-VM host state immutably without entering JS.
    pub fn with_user_data<T: Any + 'static, R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        store::with_user_data(self.vm_id, f)
    }

    /// Borrows typed per-VM host state mutably without entering JS.
    pub fn with_user_data_mut<T: Any + 'static, R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        store::with_user_data_mut(self.vm_id, f)
    }

    /// Returns unhandled promise rejections collected since the last call.
    pub fn take_unhandled_rejections(&mut self) -> Vec<String> {
        std::mem::take(&mut self.unhandled)
    }

    /// Microtasks are drained automatically by `psychoscript::Session::call`.
    #[inline]
    pub fn has_pending_jobs(&self) -> bool {
        false
    }

    /// Microtasks are drained automatically by `psychoscript::Session::call`.
    #[inline]
    pub fn drain_jobs(&mut self) -> Result<(), psychoscript::Diagnostic> {
        Ok(())
    }

    /// Slice limits are configured on the runtime and reset per call by `drive_session`.
    #[inline]
    pub fn arm_slice(&mut self, _limit_ms: u64) {}

    #[inline]
    pub fn disarm_slice(&mut self) {}

    /// Idle GC runs automatically after every session call.
    #[inline]
    pub fn gc_step(&mut self) {}

    #[inline]
    pub fn collect_garbage(&mut self) {}

    #[inline]
    pub fn memory_bytes(&self) -> usize {
        0
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        store::unregister_vm(self.vm_id);
    }
}