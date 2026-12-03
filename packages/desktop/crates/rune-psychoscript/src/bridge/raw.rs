//! Lifetime-erased `RawHost` trait and `RawCtx<'a, 'b>` wrapping `psychoscript::HostCtx<'a>`.

use std::cell::Cell;

use super::{SlotKind, Val, ValHandle};

thread_local! {
    static NEXT_FRAME_GEN: Cell<u32> = const { Cell::new(1) };
}

fn next_frame_gen() -> u32 {
    NEXT_FRAME_GEN
        .try_with(|c| {
            let cur = c.get();
            c.set(cur.wrapping_add(1).max(1));
            cur
        })
        .unwrap_or(1)
}

#[derive(Default)]
struct HelperCache<'a> {
    pin: Option<psychoscript::Val<'a>>,
    get: Option<psychoscript::Val<'a>>,
    unpin: Option<psychoscript::Val<'a>>,
    wrap: Option<psychoscript::Val<'a>>,
    bytes: Option<psychoscript::Val<'a>>,
    format: Option<psychoscript::Val<'a>>,
    frozen_id: Option<psychoscript::Val<'a>>,
    is_frozen: Option<psychoscript::Val<'a>>,
    set_global: Option<psychoscript::Val<'a>>,
    get_global: Option<psychoscript::Val<'a>>,
}

pub(crate) struct RawCtx<'a, 'b> {
    inner: &'b mut psychoscript::HostCtx<'a>,
    frame_gen: u32,
    vals: Vec<psychoscript::Val<'a>>,
    vm_id: u64,
    helpers_obj: psychoscript::Val<'a>,
    helpers: HelperCache<'a>,
    fatal_hit: bool,
}

impl<'a, 'b> RawCtx<'a, 'b> {
    pub(crate) fn new(
        inner: &'b mut psychoscript::HostCtx<'a>,
        vm_id: u64,
        helpers_obj: psychoscript::Val<'a>,
    ) -> Self {
        RawCtx {
            inner,
            frame_gen: next_frame_gen(),
            vals: Vec::new(),
            vm_id,
            helpers_obj,
            helpers: HelperCache::default(),
            fatal_hit: false,
        }
    }

    #[inline]
    pub(crate) fn intern(&mut self, v: psychoscript::Val<'a>) -> Val {
        if v.is_undefined() {
            return Val::Undefined;
        }
        if v.is_null() {
            return Val::Null;
        }
        if let Some(b) = v.as_bool() {
            return Val::Bool(b);
        }
        if let Some(n) = v.as_f64() {
            return Val::Num(n);
        }
        let kind = match self.inner.type_of(v) {
            "string" => SlotKind::Str,
            "function" => SlotKind::Function,
            "object" => {
                if self.inner.is_array(v) {
                    SlotKind::Array
                } else if self.inner.bytes(v).is_some() {
                    SlotKind::Bytes
                } else {
                    SlotKind::Object
                }
            }
            _ => SlotKind::Other,
        };
        let idx = self.vals.len() as u32;
        self.vals.push(v);
        Val::Slot(self.frame_gen, idx, kind)
    }

    #[inline]
    pub(crate) fn intern_with_kind(&mut self, v: psychoscript::Val<'a>, kind: SlotKind) -> Val {
        let idx = self.vals.len() as u32;
        self.vals.push(v);
        Val::Slot(self.frame_gen, idx, kind)
    }

    #[inline]
    pub(crate) fn to_inner(&self, v: Val) -> psychoscript::Val<'a> {
        match v {
            Val::Undefined => psychoscript::Val::undefined(),
            Val::Null => psychoscript::Val::null(),
            Val::Bool(b) => psychoscript::Val::bool(b),
            Val::Num(n) => psychoscript::Val::num(n),
            Val::Slot(fgen, idx, _) => {
                debug_assert_eq!(
                    fgen, self.frame_gen,
                    "stale Val::Slot used across HostCtx call frames"
                );
                if fgen != self.frame_gen {
                    return psychoscript::Val::undefined();
                }
                self.vals
                    .get(idx as usize)
                    .copied()
                    .unwrap_or_else(psychoscript::Val::undefined)
            }
        }
    }

    fn helper(&mut self, name: &str) -> Option<psychoscript::Val<'a>> {
        let cached = match name {
            "pin" => &mut self.helpers.pin,
            "get" => &mut self.helpers.get,
            "unpin" => &mut self.helpers.unpin,
            "wrap" => &mut self.helpers.wrap,
            "bytes" => &mut self.helpers.bytes,
            "format" => &mut self.helpers.format,
            "frozenId" => &mut self.helpers.frozen_id,
            "isFrozen" => &mut self.helpers.is_frozen,
            "setGlobal" => &mut self.helpers.set_global,
            "getGlobal" => &mut self.helpers.get_global,
            _ => return None,
        };
        if let Some(v) = *cached {
            return Some(v);
        }
        let fetched = self.inner.get(self.helpers_obj, name).ok()?;
        *cached = Some(fetched);
        Some(fetched)
    }

    fn call_helper(
        &mut self,
        name: &str,
        args: &[psychoscript::Val<'a>],
    ) -> Option<psychoscript::Val<'a>> {
        let f = self.helper(name)?;
        match self.inner.call(f, self.helpers_obj, args) {
            Ok(v) => Some(v),
            Err(e) => {
                if e.is_undefined() {
                    self.fatal_hit = true;
                }
                None
            }
        }
    }
}

pub(crate) trait RawHost {
    fn is_fatal(&self) -> bool;
    fn type_of_other(&self, v: Val) -> &'static str;
    fn text(&self, v: Val) -> Option<String>;
    fn bytes_copy(&self, v: Val) -> Option<Vec<u8>>;
    fn format_obj(&mut self, v: Val) -> String;
    fn new_str(&mut self, s: &str) -> Val;
    fn new_object(&mut self) -> Val;
    fn new_array(&mut self) -> Val;
    fn new_bytes(&mut self, bytes: &[u8]) -> Val;
    fn error(&mut self, msg: &str) -> Val;
    fn type_error(&mut self, msg: &str) -> Val;
    fn obj_get(&mut self, o: Val, name: &str) -> Option<Val>;
    fn obj_set(&mut self, o: Val, name: &str, v: Val);
    fn obj_entries(&mut self, o: Val) -> Vec<(String, Val)>;
    fn obj_is_frozen(&mut self, o: Val) -> bool;
    fn obj_id(&mut self, o: Val) -> Option<u32>;
    fn array_len(&mut self, a: Val) -> Option<usize>;
    fn array_get(&mut self, a: Val, index: usize) -> Option<Val>;
    fn array_push(&mut self, a: Val, item: Val);
    fn set_global(&mut self, name: &str, v: Val);
    fn get_global(&mut self, name: &str) -> Option<Val>;
    fn wrap_local_fn(&mut self, fn_id: u32) -> Val;
    fn call_fn_val(&mut self, f: Val, this: Val, args: &[Val]) -> Result<Val, Val>;
    fn pin_val(&mut self, v: Val) -> ValHandle;
    fn get_val(&mut self, pin_id: u64) -> Val;
    fn unpin_slot(&mut self, pin_id: u64);
    fn eval_compiled(&mut self, module: &psychoscript::CompiledModule) -> Result<Val, Val>;
    fn eval_module(&mut self, source: &str, name: &str) -> Result<Val, Val>;
}

impl RawHost for RawCtx<'_, '_> {
    fn is_fatal(&self) -> bool {
        self.fatal_hit
    }

    fn type_of_other(&self, v: Val) -> &'static str {
        self.inner.type_of(self.to_inner(v))
    }

    fn text(&self, v: Val) -> Option<String> {
        self.inner.text(self.to_inner(v)).map(|c| c.into_owned())
    }

    fn bytes_copy(&self, v: Val) -> Option<Vec<u8>> {
        self.inner.bytes(self.to_inner(v)).map(|b| b.to_vec())
    }

    fn format_obj(&mut self, v: Val) -> String {
        let iv = self.to_inner(v);
        if let Some(res) = self.call_helper("format", &[iv])
            && let Some(s) = self.inner.text(res)
        {
            return s.into_owned();
        }
        self.inner.type_of(iv).to_owned()
    }

    fn new_str(&mut self, s: &str) -> Val {
        let v = self.inner.string(s);
        self.intern_with_kind(v, SlotKind::Str)
    }

    fn new_object(&mut self) -> Val {
        let v = self.inner.object();
        self.intern_with_kind(v, SlotKind::Object)
    }

    fn new_array(&mut self) -> Val {
        let v = self.inner.array(&[]);
        self.intern_with_kind(v, SlotKind::Array)
    }

    fn new_bytes(&mut self, bytes: &[u8]) -> Val {
        let len = psychoscript::Val::num(bytes.len() as f64);
        let Some(arr) = self.call_helper("bytes", &[len]) else {
            return Val::Undefined;
        };
        if !bytes.is_empty()
            && let Some(dst) = self.inner.bytes_mut(arr)
            && dst.len() == bytes.len()
        {
            dst.copy_from_slice(bytes);
        }
        self.intern_with_kind(arr, SlotKind::Bytes)
    }

    fn error(&mut self, msg: &str) -> Val {
        let v = self.inner.error(msg);
        self.intern_with_kind(v, SlotKind::Object)
    }

    fn type_error(&mut self, msg: &str) -> Val {
        let v = self.inner.type_error(msg);
        self.intern_with_kind(v, SlotKind::Object)
    }

    fn obj_get(&mut self, o: Val, name: &str) -> Option<Val> {
        let io = self.to_inner(o);
        let got = self.inner.get(io, name).ok()?;
        if got.is_undefined() {
            return None;
        }
        Some(self.intern(got))
    }

    fn obj_set(&mut self, o: Val, name: &str, v: Val) {
        let io = self.to_inner(o);
        let iv = self.to_inner(v);
        let _ = self.inner.set(io, name, iv);
    }

    fn obj_entries(&mut self, o: Val) -> Vec<(String, Val)> {
        let io = self.to_inner(o);
        let raw_keys = self.inner.keys(io);
        let mut out = Vec::with_capacity(raw_keys.len());
        for kv in raw_keys {
            let Some(name) = self.inner.text(kv).map(|c| c.into_owned()) else {
                continue;
            };
            let val = match self.inner.get(io, &name) {
                Ok(v) => self.intern(v),
                Err(_) => Val::Undefined,
            };
            out.push((name, val));
        }
        out
    }

    fn obj_is_frozen(&mut self, o: Val) -> bool {
        let io = self.to_inner(o);
        self.call_helper("isFrozen", &[io])
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    fn obj_id(&mut self, o: Val) -> Option<u32> {
        let io = self.to_inner(o);
        let id = self
            .call_helper("frozenId", &[io])
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u32;
        (id > 0).then_some(id)
    }

    fn array_len(&mut self, a: Val) -> Option<usize> {
        let ia = self.to_inner(a);
        let len = self.inner.get(ia, "length").ok()?.as_f64()?;
        (len.is_finite() && len >= 0.0).then_some(len as usize)
    }

    fn array_get(&mut self, a: Val, index: usize) -> Option<Val> {
        let idx = u32::try_from(index).ok()?;
        let ia = self.to_inner(a);
        let got = self.inner.get_index(ia, idx).ok()?;
        Some(self.intern(got))
    }

    fn array_push(&mut self, a: Val, item: Val) {
        let ia = self.to_inner(a);
        let iv = self.to_inner(item);
        let len = self
            .inner
            .get(ia, "length")
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u32;
        let _ = self.inner.set_index(ia, len, iv);
    }

    fn set_global(&mut self, name: &str, v: Val) {
        let name_val = self.inner.string(name);
        let iv = self.to_inner(v);
        let _ = self.call_helper("setGlobal", &[name_val, iv]);
    }

    fn get_global(&mut self, name: &str) -> Option<Val> {
        let name_val = self.inner.string(name);
        let got = self.call_helper("getGlobal", &[name_val])?;
        if got.is_undefined() {
            return None;
        }
        Some(self.intern(got))
    }

    fn wrap_local_fn(&mut self, fn_id: u32) -> Val {
        let id_arg = psychoscript::Val::num(fn_id as f64);
        match self.call_helper("wrap", &[id_arg]) {
            Some(f) => self.intern_with_kind(f, SlotKind::Function),
            None => Val::Undefined,
        }
    }

    fn call_fn_val(&mut self, f: Val, this: Val, args: &[Val]) -> Result<Val, Val> {
        let inf = self.to_inner(f);
        let inthis = self.to_inner(this);
        let inargs: Vec<psychoscript::Val<'_>> = args.iter().map(|&a| self.to_inner(a)).collect();
        match self.inner.call(inf, inthis, &inargs) {
            Ok(v) => Ok(self.intern(v)),
            Err(e) => {
                if e.is_undefined() {
                    self.fatal_hit = true;
                }
                Err(self.intern(e))
            }
        }
    }

    fn pin_val(&mut self, v: Val) -> ValHandle {
        let iv = self.to_inner(v);
        let pin_id = self
            .call_helper("pin", &[iv])
            .and_then(|r| r.as_f64())
            .unwrap_or(0.0) as u64;
        ValHandle {
            vm_id: self.vm_id,
            pin_id,
        }
    }

    fn get_val(&mut self, pin_id: u64) -> Val {
        let id_arg = psychoscript::Val::num(pin_id as f64);
        match self.call_helper("get", &[id_arg]) {
            Some(v) => self.intern(v),
            None => Val::Undefined,
        }
    }

    fn unpin_slot(&mut self, pin_id: u64) {
        let id_arg = psychoscript::Val::num(pin_id as f64);
        let _ = self.call_helper("unpin", &[id_arg]);
    }

    fn eval_compiled(&mut self, module: &psychoscript::CompiledModule) -> Result<Val, Val> {
        match self.inner.eval_compiled(module) {
            Ok(v) => Ok(self.intern(v)),
            Err(e) => {
                if e.is_undefined() {
                    self.fatal_hit = true;
                }
                Err(self.intern(e))
            }
        }
    }

    fn eval_module(&mut self, source: &str, name: &str) -> Result<Val, Val> {
        match self.inner.eval_module(source, name) {
            Ok(v) => Ok(self.intern(v)),
            Err(e) => {
                if e.is_undefined() {
                    self.fatal_hit = true;
                }
                Err(self.intern(e))
            }
        }
    }
}