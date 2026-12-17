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
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Completer, Data, JsError, JsResult, JsVal};
use serde::de::DeserializeOwned;

use crate::js::{JsArgs, arg_opt_str, arg_str, decode_err, decode_val_as, opt_arg};

pub use crate::generated::{records, services};

// ---- Half availability checks -----------------------------------------------------------------

/// Rejects registering `service` in a disallowed plugin `half` with the canonical contract error.
#[inline]
pub fn check_service_half(service: &str, halves: &[spec::Half], half: spec::Half) -> JsResult<()> {
    if halves.contains(&half) {
        Ok(())
    } else {
        Err(JsError::runtime(spec::service_half_error(service, half)))
    }
}

/// Rejects invoking `service.method` in a disallowed plugin `half` with the canonical contract error.
#[inline]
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
        Err(JsError::runtime(spec::method_half_error(service, method, half)))
    }
}

// ---- Checked argument decoders ----------------------------------------------------------------

/// Reads an optional raw JS value at `index`: returns `None` for `null`, `undefined`, or omitted.
#[inline]
pub fn arg_opt_val(args: impl JsArgs, index: usize) -> Option<Val> {
    let v = args.arg(index);
    (!v.is_nullish()).then_some(v)
}

/// Collects all positional arguments from `start` onward as raw JS [`Val`]s (for `...any`).
pub fn arg_rest_vals(args: impl JsArgs, start: usize) -> Vec<Val> {
    let len = args.arg_len();
    if start >= len {
        return Vec::new();
    }
    (start..len).map(|i| args.arg(i)).collect()
}

/// Reads an optional string array at `index`, returning `None` for `null`, `undefined`, or omitted.
pub fn arg_opt_str_vec(ctx: &HostCtx<'_>, args: impl JsArgs, index: usize) -> JsResult<Option<Vec<String>>> {
    if args.arg(index).is_nullish() {
        return Ok(None);
    }
    crate::js::arg_str_vec(ctx, args, index).map(Some)
}

/// Reads a required array of contract records at `index`, accepting an empty `{}` as `[]`
/// (matching `opencode_plugin_spec::lenient::seq`) while preserving `"{label}: {err}"`.
pub fn arg_record_vec<T: DeserializeOwned>(
    ctx: &HostCtx<'_>,
    args: impl JsArgs,
    index: usize,
    label: &str,
) -> JsResult<Vec<T>> {
    match Data::from_val(ctx, args.arg(index)) {
        Data::Map(m) if m.is_empty() => Ok(Vec::new()),
        other => crate::js::decode_data(&other).map_err(|e| decode_err(label, &e)),
    }
}

/// Decoded contract record paired with its original JS object [`Val`] so hosts can inspect
/// non-data fields (callbacks such as `onClick` / `run` or binary `Uint8Array` buffers) using
/// generated static `KEY_*` constants without discarding or re-decoding them.
pub struct RecordWithRaw<T> {
    pub data: T,
    pub raw: Val,
}

/// Reads a required contract record paired with its raw JS [`Val`] at `index`.
pub fn arg_record_with_raw<T: DeserializeOwned>(
    ctx: &HostCtx<'_>,
    args: impl JsArgs,
    index: usize,
    label: &str,
) -> JsResult<RecordWithRaw<T>> {
    let raw = args.arg(index);
    Ok(RecordWithRaw { data: decode_val_as(ctx, raw, label)?, raw })
}

/// Reads an optional contract record paired with its raw JS [`Val`] at `index`.
pub fn arg_opt_record_with_raw<T: DeserializeOwned>(
    ctx: &HostCtx<'_>,
    args: impl JsArgs,
    index: usize,
    label: &str,
) -> JsResult<Option<RecordWithRaw<T>>> {
    opt_arg(args, index, |raw| Ok(RecordWithRaw { data: decode_val_as(ctx, raw, label)?, raw }))
}

/// Reads an optional contract record at `index`, returning `None` for `null`, `undefined`, or
/// omitted arguments (distinguishing absent/null from `{}` while preserving `"{label}: {err}"`).
pub fn arg_opt_record<T: DeserializeOwned>(
    ctx: &HostCtx<'_>,
    args: impl JsArgs,
    index: usize,
    label: &str,
) -> JsResult<Option<T>> {
    opt_arg(args, index, |v| decode_val_as(ctx, v, label))
}

fn parse_enum<E>(raw: &str, name: &'static str, parse: fn(&str) -> Option<E>) -> JsResult<E> {
    parse(raw).ok_or_else(|| JsError::runtime(format!("unknown {name} {raw:?}")))
}

/// Reads a required contract string enum at `index`, preserving `"unknown {name} {raw:?}"`.
pub fn arg_enum<E>(
    ctx: &HostCtx<'_>,
    args: impl JsArgs,
    index: usize,
    name: &'static str,
    parse: fn(&str) -> Option<E>,
) -> JsResult<E> {
    parse_enum(&arg_str(ctx, args, index)?, name, parse)
}

/// Reads an optional contract string enum at `index`, preserving `"unknown {name} {raw:?}"`.
pub fn arg_opt_enum<E>(
    ctx: &HostCtx<'_>,
    args: impl JsArgs,
    index: usize,
    name: &'static str,
    parse: fn(&str) -> Option<E>,
) -> JsResult<Option<E>> {
    arg_opt_str(ctx, args, index)?.map(|raw| parse_enum(&raw, name, parse)).transpose()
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

/// Builds a plain JS object from stack-allocated `(key, Option<Val>)` pairs without
/// monomorphizing a [`Record::build`](rune_psychoscript::Record::build) closure per record type.
/// `None` entries are omitted; `pairs.len()` preserves the pre-reserved property slot count.
pub fn val_from_pairs(ctx: &mut HostCtx<'_>, pairs: &[(Key, Option<Val>)]) -> Val {
    let out = ctx.new_object(pairs.len());
    for &(k, v) in pairs {
        if let Some(val) = v {
            ctx.obj_set(out, k, val);
        }
    }
    out
}

/// Builds a [`Data::Map`] from stack-allocated `(key, Option<Data>)` pairs without
/// duplicating `BTreeMap::insert` calls across generated record encoders or cloning [`Data`].
/// `None` entries are omitted; `Some(Data::Nil)` is preserved for required fields.
pub fn data_from_pairs(pairs: &mut [(&str, Option<Data>)]) -> Data {
    let mut out = BTreeMap::new();
    for (k, v) in pairs {
        if let Some(val) = v.take() {
            out.insert((*k).to_owned(), val);
        }
    }
    Data::Map(out)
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
    crate::js::json_to_data(&v)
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

impl<T: EncodeVal> EncodeVal for Vec<T> {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let vals: Vec<Val> = self.into_iter().map(|item| item.encode_val(ctx)).collect();
        ctx.new_array_from(&vals)
    }
}

impl<T: EncodeData> EncodeData for Vec<T> {
    fn encode_data(self) -> Data {
        Data::List(self.into_iter().map(EncodeData::encode_data).collect())
    }
}

impl<T: EncodeVal> EncodeVal for BTreeMap<String, T> {
    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {
        let out = ctx.new_object(self.len());
        for (k, v) in self {
            let val = v.encode_val(ctx);
            ctx.obj_set_str(out, &k, val);
        }
        out
    }
}

impl<T: EncodeData> EncodeData for BTreeMap<String, T> {
    fn encode_data(self) -> Data {
        Data::Map(self.into_iter().map(|(k, v)| (k, v.encode_data())).collect())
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
    #[inline]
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
        self.inner.reject(message);
    }

    /// Extracts the underlying untyped [`Completer`] when forwarding into an existing host queue.
    #[inline]
    pub fn into_raw(self) -> Completer {
        self.inner
    }
}
