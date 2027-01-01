//! Runtime bridge for contract-generated PsychoScript service bindings and record codecs.
//!
//! `crates/opencode-plugin-runtime/src/generated/` is emitted directly from
//! `crates/opencode-plugin-spec/contract.json` by `cargo run -p opencode-plugin-spec -- --write`.
//! This module supplies the small, `App`-independent runtime primitives those bindings call:
//! half availability checks, checked enum/optional argument extractors preserving exact error
//! messages, [`EncodeVal`] / [`EncodeData`] traits, type-tagged cached JS values ([`TypedVal`],
//! [`TypedPin`], [`Encoded`]), and compile-time typed async Promise completion ([`TypedCompleter`]).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::marker::PhantomData;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{DirectArgs, HostCtx, Val};
use rune_psychoscript::{Completer, Data, JsError, JsResult, JsVal};
use serde::de::DeserializeOwned;

use crate::js::{decode_data, decode_err, decode_opt_arg_as, decode_val_as, non_string_arg_err};

pub use crate::generated::{records, services};

// ---- Half availability checks -----------------------------------------------------------------

#[cold]
#[inline(never)]
fn service_half_err(service: &str, half: spec::Half) -> JsError {
    JsError::runtime(spec::service_half_error(service, half))
}

#[cold]
#[inline(never)]
fn method_half_err(service: &str, method: &str, half: spec::Half) -> JsError {
    JsError::runtime(spec::method_half_error(service, method, half))
}

/// Rejects registering `service` in a disallowed plugin `half` with the canonical contract error.
#[inline(never)]
pub fn check_service_half(service: &str, halves: &[spec::Half], half: spec::Half) -> JsResult<()> {
    if halves.contains(&half) {
        Ok(())
    } else {
        Err(service_half_err(service, half))
    }
}

/// Rejects invoking `service.method` in a disallowed plugin `half` with the canonical contract error.
#[inline(never)]
pub fn check_method_half(
    service: &str,
    method: &str,
    service_halves: &[spec::Half],
    method_halves: &[spec::Half],
    half: spec::Half,
) -> JsResult<()> {
    let allowed = if method_halves.is_empty() { service_halves } else { method_halves };
    if allowed.contains(&half) {
        Ok(())
    } else {
        Err(method_half_err(service, method, half))
    }
}

// ---- Checked argument decoders ----------------------------------------------------------------

/// Reads an optional raw JS value at `index`: returns `None` for `null`, `undefined`, or omitted.
pub fn arg_opt_val(args: DirectArgs<'_>, index: usize) -> Option<Val> {
    let v = args.get(index);
    (!v.is_nullish()).then_some(v)
}

/// Collects all positional arguments from `start` onward as raw JS [`Val`]s (for `...any`).
pub fn arg_rest_vals(args: DirectArgs<'_>, start: usize) -> Vec<Val> {
    let len = args.len();
    if start >= len {
        return Vec::new();
    }
    (start..len).map(|i| args.get(i)).collect()
}

/// Reads an optional string array at `index`, returning `None` for `null`, `undefined`, or omitted.
pub fn arg_opt_str_vec(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
) -> JsResult<Option<Vec<String>>> {
    if args.get(index).is_nullish() {
        return Ok(None);
    }
    crate::js::arg_str_vec(ctx, args, index).map(Some)
}

#[inline(never)]
fn record_vec_data(ctx: &HostCtx<'_>, val: Val) -> Option<Data> {
    match Data::from_val(ctx, val) {
        Data::Map(m) if m.is_empty() => None,
        other => Some(other),
    }
}

/// Reads a required array of contract records at `index`, accepting an empty `{}` as `[]`
/// (matching `opencode_plugin_spec::lenient::seq`) while preserving `"{label}: {err}"`.
pub fn arg_record_vec<T: DeserializeOwned>(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
    label: &str,
) -> JsResult<Vec<T>> {
    let Some(data) = record_vec_data(ctx, args.get(index)) else {
        return Ok(Vec::new());
    };
    decode_data(&data).map_err(|e| decode_err(label, e))
}

/// Decoded contract record paired with its original JS object [`Val`] so hosts can inspect
/// non-data fields (callbacks such as `onClick` / `run` or binary `Uint8Array` buffers) using
/// generated static `KEY_*` constants without discarding or re-decoding them.
pub struct RecordWithRaw<T> {
    pub data: T,
    pub raw: Val,
}

/// Reads a required contract record paired with its raw JS [`Val`] at `index`.
#[inline]
pub fn arg_record_with_raw<T: DeserializeOwned>(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
    label: &str,
) -> JsResult<RecordWithRaw<T>> {
    let raw = args.get(index);
    Ok(RecordWithRaw { data: decode_val_as(ctx, raw, label)?, raw })
}

/// Reads an optional contract record paired with its raw JS [`Val`] at `index`.
pub fn arg_opt_record_with_raw<T: DeserializeOwned>(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
    label: &str,
) -> JsResult<Option<RecordWithRaw<T>>> {
    let raw = args.get(index);
    if raw.is_nullish() {
        Ok(None)
    } else {
        Ok(Some(RecordWithRaw { data: decode_val_as(ctx, raw, label)?, raw }))
    }
}

/// Reads an optional contract record at `index`, returning `None` for `null`, `undefined`, or
/// omitted arguments (distinguishing absent/null from `{}` while preserving `"{label}: {err}"`).
#[inline]
pub fn arg_opt_record<T: DeserializeOwned>(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
    label: &str,
) -> JsResult<Option<T>> {
    decode_opt_arg_as(ctx, args, index, label)
}

#[cold]
#[inline(never)]
fn unknown_enum_err(name: &'static str, raw: &str) -> JsError {
    JsError::runtime(format!("unknown {name} {raw:?}"))
}

#[inline(never)]
fn arg_enum_dyn(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
    name: &'static str,
    optional: bool,
    try_parse: &mut dyn FnMut(&str) -> bool,
) -> JsResult<()> {
    let v = args.get(index);
    if optional && v.is_nullish() {
        return Ok(());
    }
    let Some(res) = ctx.with_str(v, |raw| {
        if try_parse(raw) { Ok(()) } else { Err(unknown_enum_err(name, raw)) }
    }) else {
        return Err(non_string_arg_err(ctx, v, index));
    };
    res
}

/// Reads a required contract string enum at `index`, preserving `"unknown {name} {raw:?}"`.
#[inline]
pub fn arg_enum<E>(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
    name: &'static str,
    parse: fn(&str) -> Option<E>,
) -> JsResult<E> {
    let mut out = None;
    arg_enum_dyn(ctx, args, index, name, false, &mut |raw| {
        out = parse(raw);
        out.is_some()
    })?;
    out.ok_or_else(|| unknown_enum_err(name, ""))
}

/// Reads an optional contract string enum at `index`, preserving `"unknown {name} {raw:?}"`.
#[inline]
pub fn arg_opt_enum<E>(
    ctx: &HostCtx<'_>,
    args: DirectArgs<'_>,
    index: usize,
    name: &'static str,
    parse: fn(&str) -> Option<E>,
) -> JsResult<Option<E>> {
    let mut out = None;
    arg_enum_dyn(ctx, args, index, name, true, &mut |raw| {
        out = parse(raw);
        out.is_some()
    })?;
    Ok(out)
}

// ---- Structured result encoders ---------------------------------------------------------------

/// Encodes a typed contract return value into a live PsychoScript [`Val`].
pub trait EncodeVal {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val;
}

/// Encodes a typed contract async return value into a `Send` [`Data`] payload.
pub trait EncodeData {
    fn encode_data(self) -> Data;
}

macro_rules! impl_encode {
    ($ty:ty, |$v:ident, $ctx:ident| $to_val:expr, $to_data:expr) => {
        impl EncodeVal for $ty {
            #[inline]
            fn encode_val(self, $ctx: &mut HostCtx<'_>) -> Val {
                let $v = self;
                $to_val
            }
        }
        impl EncodeData for $ty {
            #[inline]
            fn encode_data(self) -> Data {
                let $v = self;
                $to_data
            }
        }
    };
}

impl EncodeVal for () {
    #[inline]
    fn encode_val(self, _ctx: &mut HostCtx<'_>) -> Val {
        Val::UNDEFINED
    }
}

impl EncodeData for () {
    #[inline]
    fn encode_data(self) -> Data {
        Data::Nil
    }
}
impl_encode!(bool, |v, _ctx| Val::bool(v), Data::Bool(v));
impl_encode!(i64, |v, _ctx| Val::from(v), Data::Integer(v));
impl_encode!(f64, |v, _ctx| Val::num(v), Data::Number(v));
impl_encode!(String, |v, ctx| ctx.new_str(&v), Data::String(v));
impl_encode!(
    serde_json::Value,
    |v, ctx| crate::js::json_to_val(ctx, &v),
    crate::js::json_into_data(v)
);

impl EncodeVal for Val {
    #[inline]
    fn encode_val(self, _ctx: &mut HostCtx<'_>) -> Val {
        self
    }
}

impl EncodeVal for Data {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        self.to_val(ctx)
    }
}

impl EncodeData for Data {
    #[inline]
    fn encode_data(self) -> Data {
        self
    }
}

/// Owned raw byte buffer for contract `buffer` async returns (encodes to JS `Uint8Array` via
/// [`Data::Bytes`], distinct from `Vec<T>` arrays).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bytes(pub Vec<u8>);

impl From<Vec<u8>> for Bytes {
    #[inline]
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl EncodeData for Bytes {
    #[inline]
    fn encode_data(self) -> Data {
        Data::Bytes(self.0)
    }
}

impl<T: EncodeVal> EncodeVal for Option<T> {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        match self {
            Some(v) => v.encode_val(ctx),
            None => Val::NULL,
        }
    }
}

impl<T: EncodeData> EncodeData for Option<T> {
    #[inline]
    fn encode_data(self) -> Data {
        match self {
            Some(v) => v.encode_data(),
            None => Data::Nil,
        }
    }
}

#[inline(never)]
fn encode_val_vec(
    ctx: &mut HostCtx<'_>,
    len: usize,
    next: &mut dyn FnMut(&mut HostCtx<'_>) -> Option<Val>,
) -> Val {
    let mut vals = Vec::with_capacity(len);
    while let Some(val) = next(ctx) {
        vals.push(val);
    }
    ctx.new_array_from(&vals)
}

#[inline(never)]
fn encode_data_vec(len: usize, next: &mut dyn FnMut() -> Option<Data>) -> Data {
    let mut vals = Vec::with_capacity(len);
    while let Some(val) = next() {
        vals.push(val);
    }
    Data::List(vals)
}

#[inline(never)]
fn encode_val_map(
    ctx: &mut HostCtx<'_>,
    len: usize,
    next: &mut dyn FnMut(&mut HostCtx<'_>) -> Option<(String, Val)>,
) -> Val {
    let out = ctx.new_object(len);
    while let Some((k, val)) = next(ctx) {
        ctx.obj_set_str(out, &k, val);
    }
    out
}

#[inline(never)]
fn encode_data_map(next: &mut dyn FnMut() -> Option<(String, Data)>) -> Data {
    let mut out = BTreeMap::new();
    while let Some((k, val)) = next() {
        out.insert(k, val);
    }
    Data::Map(out)
}

impl<T: EncodeVal> EncodeVal for Vec<T> {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let len = self.len();
        let mut iter = self.into_iter();
        encode_val_vec(ctx, len, &mut |ctx| iter.next().map(|item| item.encode_val(ctx)))
    }
}

impl<T: EncodeData> EncodeData for Vec<T> {
    #[inline]
    fn encode_data(self) -> Data {
        let len = self.len();
        let mut iter = self.into_iter();
        encode_data_vec(len, &mut || iter.next().map(EncodeData::encode_data))
    }
}

impl<T: EncodeVal> EncodeVal for BTreeMap<String, T> {
    #[inline]
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let len = self.len();
        let mut iter = self.into_iter();
        encode_val_map(ctx, len, &mut |ctx| iter.next().map(|(k, v)| (k, v.encode_val(ctx))))
    }
}

impl<T: EncodeData> EncodeData for BTreeMap<String, T> {
    #[inline]
    fn encode_data(self) -> Data {
        let mut iter = self.into_iter();
        encode_data_map(&mut || iter.next().map(|(k, v)| (k, v.encode_data())))
    }
}

// ---- Type-tagged cached values & typed async completer ----------------------------------------

/// A live PsychoScript [`Val`] guaranteed by construction to encode contract type `T`.
pub struct TypedVal<T> {
    val: Val,
    _ty: PhantomData<fn() -> T>,
}

impl<T> Clone for TypedVal<T> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for TypedVal<T> {}

impl<T> TypedVal<T> {
    /// Encodes `value` into a live [`Val`] tagged with `T`.
    #[inline]
    pub fn encode(ctx: &mut HostCtx<'_>, value: T) -> Self
    where
        T: EncodeVal,
    {
        Self { val: value.encode_val(ctx), _ty: PhantomData }
    }

    /// Builds, deeply freezes, and caches a `T` snapshot in the VM's snapshot cache.
    pub fn snapshot(
        ctx: &mut HostCtx<'_>,
        slot: &str,
        stamp: u64,
        build: impl FnOnce() -> JsResult<T>,
    ) -> JsResult<Self>
    where
        T: EncodeVal,
    {
        let val = crate::js::snapshot(ctx, slot, stamp, |ctx| Ok(build()?.encode_val(ctx)))?;
        Ok(Self { val, _ty: PhantomData })
    }

    /// Unwraps the underlying live [`Val`].
    #[inline]
    pub fn into_val(self) -> Val {
        self.val
    }
}

impl<T> TypedVal<Option<T>> {
    /// A null optional value tagged as `Option<T>`.
    #[inline]
    pub fn null() -> Self {
        Self { val: Val::NULL, _ty: PhantomData }
    }

    /// Wraps a non-null `TypedVal<T>` as `TypedVal<Option<T>>`.
    #[inline]
    pub fn some(value: TypedVal<T>) -> Self {
        Self { val: value.val, _ty: PhantomData }
    }

    /// Returns the inner `TypedVal<T>` when this optional JS value is neither `null` nor `undefined`.
    #[inline]
    pub fn as_some(self) -> Option<TypedVal<T>> {
        (!self.val.is_nullish()).then_some(TypedVal { val: self.val, _ty: PhantomData })
    }
}

/// Zero-overhead builder for assembling a JS array of already-encoded [`TypedVal<T>`] items
/// (such as per-item VM snapshot hits) without cloning or re-encoding them.
pub struct TypedVec<T> {
    items: Vec<Val>,
    _ty: PhantomData<fn() -> T>,
}

impl<T> TypedVec<T> {
    /// Allocates capacity for `cap` pre-encoded items.
    #[inline]
    pub fn with_capacity(cap: usize) -> Self {
        Self { items: Vec::with_capacity(cap), _ty: PhantomData }
    }

    /// Reserves space for at least `additional` more pre-encoded items.
    #[inline]
    pub fn reserve(&mut self, additional: usize) {
        self.items.reserve(additional);
    }

    /// Appends one pre-encoded item.
    #[inline]
    pub fn push(&mut self, item: TypedVal<T>) {
        self.items.push(item.into_val());
    }

    /// Packs the accumulated items into a live JS array tagged as `Vec<T>`.
    #[inline]
    pub fn finish(self, ctx: &mut HostCtx<'_>) -> TypedVal<Vec<T>> {
        TypedVal { val: ctx.new_array_from(&self.items), _ty: PhantomData }
    }
}

/// A live JS host-object handle [`Val`] tagged with its contract `object` marker `T`
/// (such as `spec::ToastHandle` or `spec::WebSocketHandle`).
pub struct HostHandle<T> {
    val: Val,
    _ty: PhantomData<fn() -> T>,
}

impl<T> Clone for HostHandle<T> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for HostHandle<T> {}

impl<T> HostHandle<T> {
    /// Tags a newly constructed host JS object [`Val`] with contract handle marker `T`.
    #[inline]
    pub fn new(val: Val) -> Self {
        Self { val, _ty: PhantomData }
    }

    /// Unwraps the underlying live JS object [`Val`].
    #[inline]
    pub fn into_val(self) -> Val {
        self.val
    }
}

impl<T> EncodeVal for HostHandle<T> {
    #[inline]
    fn encode_val(self, _ctx: &mut HostCtx<'_>) -> Val {
        self.val
    }
}

/// A GC-pinned PsychoScript [`JsVal`] guaranteed by construction to encode contract type `T`.
pub struct TypedPin<T> {
    pin: JsVal,
    _ty: PhantomData<fn() -> T>,
}

impl<T> TypedPin<T> {
    /// Pins an already-encoded [`TypedVal<T>`] inside the current VM.
    #[inline]
    pub fn pin(ctx: &mut HostCtx<'_>, value: TypedVal<T>) -> Option<Self> {
        JsVal::pin(ctx, value.into_val()).map(|pin| Self { pin, _ty: PhantomData })
    }

    /// Reads the pinned [`TypedVal<T>`] back out in the current VM.
    #[inline]
    pub fn val(&self, ctx: &HostCtx<'_>) -> TypedVal<T> {
        TypedVal { val: self.pin.val(ctx), _ty: PhantomData }
    }
}

/// Return value for sync heap-allocated contract types: either a fresh Rust `T` or a cached
/// [`TypedVal<T>`] produced via [`TypedVal::snapshot`] or [`TypedPin`].
pub enum Encoded<T> {
    Value(T),
    Ready(TypedVal<T>),
}

impl<T> From<T> for Encoded<T> {
    #[inline]
    fn from(value: T) -> Self {
        Self::Value(value)
    }
}

impl<T> From<TypedVal<T>> for Encoded<T> {
    #[inline]
    fn from(value: TypedVal<T>) -> Self {
        Self::Ready(value)
    }
}

impl<T: EncodeVal> Encoded<T> {
    #[inline]
    pub fn into_val(self, ctx: &mut HostCtx<'_>) -> Val {
        match self {
            Self::Value(v) => v.encode_val(ctx),
            Self::Ready(tv) => tv.into_val(),
        }
    }
}

#[cold]
#[inline(never)]
fn reject_completer(inner: Completer, message: String) {
    inner.reject(message);
}

/// Compile-time typed wrapper around [`Completer`] enforcing the contract's Promise return `T`.
pub struct TypedCompleter<T> {
    inner: Completer,
    _ty: PhantomData<fn(T)>,
}

impl<T> TypedCompleter<T> {
    #[inline]
    pub fn new(inner: Completer) -> Self {
        Self { inner, _ty: PhantomData }
    }

    /// Resolves the JS Promise with `value`, encoded via its contract [`EncodeData`] impl.
    #[inline]
    pub fn resolve(self, value: T)
    where
        T: EncodeData,
    {
        self.inner.complete(value.encode_data());
    }

    /// Rejects the JS Promise with `Error(message)`.
    #[inline]
    pub fn reject(self, message: impl Into<String>) {
        reject_completer(self.inner, message.into());
    }

    /// Extracts the underlying untyped [`Completer`] when forwarding into an existing host queue.
    #[inline]
    pub fn into_raw(self) -> Completer {
        self.inner
    }
}
