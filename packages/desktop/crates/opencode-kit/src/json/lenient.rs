//! Zero-allocation streaming JSON scalar/key visitors (`Atom`, `KeyStr`, `Lenient*`,
//! `StrictIgnored`, `StrictLenient*`) and lenient non-container visitor helpers/macros
//! (`drain_seq`, `drain_map`, `strict_drain_seq`, `strict_drain_map`, `lenient_arms!`,
//! `map_visitor!`, `seq_visitor!`): unexpected field value types drain cleanly without aborting
//! decoding, while JSON syntax errors still fail with `serde_json::Error`. The `Strict*` variants
//! use `deserialize_any` rather than `IgnoredAny` so ignored values still reject unpaired UTF-16
//! surrogate escapes (`\uD800`) and out-of-range numbers (`1e999`) identically to
//! `serde_json::Value`.

mod strict_containers;

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

pub use strict_containers::{
    DataList, OptDataList, SeqElement, SeqItem, StrictOptSeq, StrictSeq, StrictStringItem,
    strict_map,
};

/// Consumes all remaining elements of a JSON array without allocating a `Value`.
pub fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

/// Consumes all remaining entries of a JSON object without allocating a `Value`.
pub fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

/// Implements the scalar/null arms of `serde::de::Visitor` by returning `$default`.
#[macro_export]
macro_rules! lenient_arms {
    ($ty:ty, $default:expr) => {
        type Value = $ty;
        fn expecting(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
            f.write_str("any JSON")
        }
        fn visit_unit<E: $crate::json::__serde::de::Error>(self) -> ::std::result::Result<$ty, E> {
            ::std::result::Result::Ok($default)
        }
        fn visit_none<E: $crate::json::__serde::de::Error>(self) -> ::std::result::Result<$ty, E> {
            ::std::result::Result::Ok($default)
        }
        fn visit_bool<E: $crate::json::__serde::de::Error>(
            self,
            _: bool,
        ) -> ::std::result::Result<$ty, E> {
            ::std::result::Result::Ok($default)
        }
        fn visit_i64<E: $crate::json::__serde::de::Error>(
            self,
            _: i64,
        ) -> ::std::result::Result<$ty, E> {
            ::std::result::Result::Ok($default)
        }
        fn visit_u64<E: $crate::json::__serde::de::Error>(
            self,
            _: u64,
        ) -> ::std::result::Result<$ty, E> {
            ::std::result::Result::Ok($default)
        }
        fn visit_f64<E: $crate::json::__serde::de::Error>(
            self,
            _: f64,
        ) -> ::std::result::Result<$ty, E> {
            ::std::result::Result::Ok($default)
        }
        fn visit_str<E: $crate::json::__serde::de::Error>(
            self,
            _: &str,
        ) -> ::std::result::Result<$ty, E> {
            ::std::result::Result::Ok($default)
        }
    };
}
pub use crate::lenient_arms;

/// Implements `serde::de::Deserialize` for a JSON-object type, returning `$default` on any
/// non-object JSON value (draining arrays without allocating).
#[macro_export]
macro_rules! map_visitor {
    ($lt:lifetime, $ty:ty, $default:expr, |$map:ident| $body:block) => {
        impl<$lt> $crate::json::__serde::de::Deserialize<$lt> for $ty {
            fn deserialize<D: $crate::json::__serde::de::Deserializer<$lt>>(
                d: D,
            ) -> ::std::result::Result<Self, D::Error> {
                struct V;
                impl<$lt> $crate::json::__serde::de::Visitor<$lt> for V {
                    $crate::json::lenient::lenient_arms!($ty, $default);
                    fn visit_seq<A: $crate::json::__serde::de::SeqAccess<$lt>>(
                        self,
                        seq: A,
                    ) -> ::std::result::Result<$ty, A::Error> {
                        $crate::json::lenient::drain_seq(seq)?;
                        ::std::result::Result::Ok($default)
                    }
                    fn visit_map<A: $crate::json::__serde::de::MapAccess<$lt>>(
                        self,
                        #[allow(unused_mut)] mut $map: A,
                    ) -> ::std::result::Result<$ty, A::Error> $body
                }
                d.deserialize_any(V)
            }
        }
    };
}
pub use crate::map_visitor;

/// Implements `serde::de::Deserialize` for a JSON-array type, returning `$default` on any
/// non-array JSON value (draining objects without allocating).
#[macro_export]
macro_rules! seq_visitor {
    ($lt:lifetime, $ty:ty, $default:expr, |$seq:ident| $body:block) => {
        impl<$lt> $crate::json::__serde::de::Deserialize<$lt> for $ty {
            fn deserialize<D: $crate::json::__serde::de::Deserializer<$lt>>(
                d: D,
            ) -> ::std::result::Result<Self, D::Error> {
                struct V;
                impl<$lt> $crate::json::__serde::de::Visitor<$lt> for V {
                    $crate::json::lenient::lenient_arms!($ty, $default);
                    fn visit_map<A: $crate::json::__serde::de::MapAccess<$lt>>(
                        self,
                        map: A,
                    ) -> ::std::result::Result<$ty, A::Error> {
                        $crate::json::lenient::drain_map(map)?;
                        ::std::result::Result::Ok($default)
                    }
                    fn visit_seq<A: $crate::json::__serde::de::SeqAccess<$lt>>(
                        self,
                        #[allow(unused_mut)] mut $seq: A,
                    ) -> ::std::result::Result<$ty, A::Error> $body
                }
                d.deserialize_any(V)
            }
        }
    };
}
pub use crate::seq_visitor;

/// Any JSON scalar (or drained array length / drained map marker) decoded without building a
/// `serde_json::Value` tree.
#[derive(Clone, Debug, PartialEq)]
pub enum Atom<'de> {
    Null,
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(Cow<'de, str>),
    Seq(usize),
    Map,
}

impl<'de> Atom<'de> {
    #[inline]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_ref()),
            _ => None,
        }
    }

    #[inline]
    pub fn into_cow(self) -> Option<Cow<'de, str>> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    #[inline]
    pub fn into_string(self) -> Option<String> {
        self.into_cow().map(Cow::into_owned)
    }

    #[inline]
    pub fn into_boxed_str(self) -> Option<Box<str>> {
        self.into_string().map(String::into_boxed_str)
    }

    #[inline]
    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Self::Bool(b) => Some(b),
            _ => None,
        }
    }

    #[inline]
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::I64(i) => Some(i),
            Self::U64(u) => i64::try_from(u).ok(),
            _ => None,
        }
    }

    #[inline]
    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Self::U64(u) => Some(u),
            Self::I64(i) => u64::try_from(i).ok(),
            _ => None,
        }
    }

    #[inline]
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::F64(f) => Some(f),
            Self::I64(i) => Some(i as f64),
            Self::U64(u) => Some(u as f64),
            _ => None,
        }
    }

    #[inline]
    pub fn as_count(&self) -> Option<u64> {
        match *self {
            Self::U64(u) => Some(u),
            Self::I64(i) => Some(if i >= 0 { i as u64 } else { 0 }),
            Self::F64(f) => Some(if f.is_finite() && f >= 0.0 { f as u64 } else { 0 }),
            _ => None,
        }
    }

    #[inline]
    pub fn seq_len(&self) -> Option<usize> {
        match *self {
            Self::Seq(n) => Some(n),
            _ => None,
        }
    }

    #[inline]
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

impl<'de> de::Deserialize<'de> for Atom<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Atom<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(Atom::Null) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(Atom::Null) }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> { Ok(Atom::Bool(v)) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(Atom::I64(v)) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(Atom::U64(v)) }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> { Ok(Atom::F64(v)) }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(Atom::Str(Cow::Borrowed(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Atom::Str(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(Atom::Str(Cow::Owned(v)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut len = 0usize;
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    len += 1;
                }
                Ok(Atom::Seq(len))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(Atom::Map)
            }
        }
        deserializer.deserialize_any(V)
    }
}

/// Zero-copy JSON object key that borrows unescaped keys directly from the input slice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyStr<'a>(pub Cow<'a, str>);

impl std::ops::Deref for KeyStr<'_> {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        &self.0
    }
}

impl<'de> de::Deserialize<'de> for KeyStr<'de> {
    #[inline]
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = KeyStr<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string key")
            }
            #[inline]
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Borrowed(v)))
            }
            #[inline]
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Owned(v.to_owned())))
            }
            #[inline]
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Owned(v)))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

/// Lenient JSON boolean: accepts `bool`, draining any other JSON value into `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LenientBool(pub Option<bool>);

impl<'de> de::Deserialize<'de> for LenientBool {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LenientBool;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> { Ok(LenientBool(Some(v))) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(LenientBool(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(LenientBool(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(LenientBool(None)) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(LenientBool(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientBool(None)) }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientBool(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(LenientBool(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(LenientBool(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// Lenient JSON unsigned 64-bit integer: accepts non-negative integers, draining any other value
/// into `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LenientU64(pub Option<u64>);

impl<'de> de::Deserialize<'de> for LenientU64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LenientU64;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(LenientU64(Some(v))) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(LenientU64(u64::try_from(v).ok()))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(LenientU64(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(LenientU64(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// Lenient JSON signed 64-bit integer: accepts integers fitting in `i64`, draining any other value
/// into `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LenientI64(pub Option<i64>);

impl<'de> de::Deserialize<'de> for LenientI64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LenientI64;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(LenientI64(Some(v))) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(LenientI64(i64::try_from(v).ok()))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(LenientI64(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(LenientI64(None)) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(LenientI64(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientI64(None)) }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientI64(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(LenientI64(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(LenientI64(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// Lenient borrowed-or-owned JSON string: borrows unescaped strings directly from input and drains
/// any non-string JSON value into `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LenientStr<'de>(pub Option<Cow<'de, str>>);

impl<'de> de::Deserialize<'de> for LenientStr<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LenientStr<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(LenientStr(Some(Cow::Borrowed(v))))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(LenientStr(Some(Cow::Owned(v.to_owned()))))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(LenientStr(Some(Cow::Owned(v))))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(LenientStr(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(LenientStr(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// Lenient owned JSON string: accepts JSON strings and drains any non-string value into `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LenientString(pub Option<String>);

impl<'de> de::Deserialize<'de> for LenientString {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LenientString;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(LenientString(Some(v.to_owned())))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(LenientString(Some(v)))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(LenientString(None)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(LenientString(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(LenientString(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(LenientString(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientString(None)) }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientString(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(LenientString(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(LenientString(None))
            }
        }
        d.deserialize_any(V)
    }
}

/// Consumes all remaining elements of a JSON array using [`StrictIgnored`] so nested lone
/// surrogates (`\uD800`) and out-of-range numbers (`1e999`) are rejected identically to
/// `serde_json::Value`.
pub fn strict_drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<StrictIgnored>()?.is_some() {}
    Ok(())
}

/// Consumes all remaining entries of a JSON object using [`StrictIgnored`] so nested lone
/// surrogates (`\uD800`) and out-of-range numbers (`1e999`) are rejected identically to
/// `serde_json::Value`.
pub fn strict_drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
    Ok(())
}

/// Zero-allocation strict JSON drain: uses `deserialize_any` so ignored values reject lone
/// surrogates (`\uD800`) and out-of-range numbers (`1e999`) identically to `serde_json::Value`,
/// unlike `serde::de::IgnoredAny`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrictIgnored;

impl<'de> de::Deserialize<'de> for StrictIgnored {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictIgnored, StrictIgnored);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(StrictIgnored)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(StrictIgnored)
            }
        }
        d.deserialize_any(V)
    }
}

macro_rules! impl_strict_lenient {
    ($lt:lifetime, $ty:ty, { $($arms:tt)* }) => {
        impl<$lt> de::Deserialize<$lt> for $ty {
            fn deserialize<D: Deserializer<$lt>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<$lt> Visitor<$lt> for V {
                    type Value = $ty;
                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("any JSON value")
                    }
                    $($arms)*
                    fn visit_seq<A: SeqAccess<$lt>>(self, seq: A) -> Result<$ty, A::Error> {
                        strict_drain_seq(seq)?;
                        Ok(Default::default())
                    }
                    fn visit_map<A: MapAccess<$lt>>(self, map: A) -> Result<$ty, A::Error> {
                        strict_drain_map(map)?;
                        Ok(Default::default())
                    }
                }
                d.deserialize_any(V)
            }
        }
    };
}

/// Strictly validating lenient JSON boolean: accepts `bool`, draining any other JSON value via
/// [`StrictIgnored`] into `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrictLenientBool(pub Option<bool>);

impl_strict_lenient!('de, StrictLenientBool, {
    fn visit_unit<E: de::Error>(self) -> Result<StrictLenientBool, E> { Ok(StrictLenientBool(None)) }
    fn visit_none<E: de::Error>(self) -> Result<StrictLenientBool, E> { Ok(StrictLenientBool(None)) }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<StrictLenientBool, E> { Ok(StrictLenientBool(Some(v))) }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<StrictLenientBool, E> { Ok(StrictLenientBool(None)) }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<StrictLenientBool, E> { Ok(StrictLenientBool(None)) }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<StrictLenientBool, E> { Ok(StrictLenientBool(None)) }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<StrictLenientBool, E> { Ok(StrictLenientBool(None)) }
});

/// Strictly validating lenient JSON unsigned 64-bit integer: accepts non-negative integers,
/// draining any other JSON value via [`StrictIgnored`] into `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrictLenientU64(pub Option<u64>);

impl_strict_lenient!('de, StrictLenientU64, {
    fn visit_unit<E: de::Error>(self) -> Result<StrictLenientU64, E> { Ok(StrictLenientU64(None)) }
    fn visit_none<E: de::Error>(self) -> Result<StrictLenientU64, E> { Ok(StrictLenientU64(None)) }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<StrictLenientU64, E> { Ok(StrictLenientU64(None)) }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<StrictLenientU64, E> { Ok(StrictLenientU64(Some(v))) }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<StrictLenientU64, E> { Ok(StrictLenientU64(u64::try_from(v).ok())) }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<StrictLenientU64, E> { Ok(StrictLenientU64(None)) }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<StrictLenientU64, E> { Ok(StrictLenientU64(None)) }
});

/// Strictly validating lenient JSON signed 64-bit integer: accepts integers fitting in `i64`,
/// draining any other JSON value via [`StrictIgnored`] into `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrictLenientI64(pub Option<i64>);

impl_strict_lenient!('de, StrictLenientI64, {
    fn visit_unit<E: de::Error>(self) -> Result<StrictLenientI64, E> { Ok(StrictLenientI64(None)) }
    fn visit_none<E: de::Error>(self) -> Result<StrictLenientI64, E> { Ok(StrictLenientI64(None)) }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<StrictLenientI64, E> { Ok(StrictLenientI64(None)) }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<StrictLenientI64, E> { Ok(StrictLenientI64(Some(v))) }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<StrictLenientI64, E> { Ok(StrictLenientI64(i64::try_from(v).ok())) }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<StrictLenientI64, E> { Ok(StrictLenientI64(None)) }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<StrictLenientI64, E> { Ok(StrictLenientI64(None)) }
});

/// Strictly validating lenient JSON number as `f64` (matching `serde_json::Value::as_f64`):
/// accepts floats and integers, draining any other JSON value via [`StrictIgnored`] into `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StrictLenientF64(pub Option<f64>);

impl_strict_lenient!('de, StrictLenientF64, {
    fn visit_unit<E: de::Error>(self) -> Result<StrictLenientF64, E> { Ok(StrictLenientF64(None)) }
    fn visit_none<E: de::Error>(self) -> Result<StrictLenientF64, E> { Ok(StrictLenientF64(None)) }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<StrictLenientF64, E> { Ok(StrictLenientF64(None)) }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<StrictLenientF64, E> { Ok(StrictLenientF64(Some(v as f64))) }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<StrictLenientF64, E> { Ok(StrictLenientF64(Some(v as f64))) }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<StrictLenientF64, E> { Ok(StrictLenientF64(Some(v))) }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<StrictLenientF64, E> { Ok(StrictLenientF64(None)) }
});

/// Strictly validating lenient borrowed-or-owned JSON string: borrows unescaped strings directly
/// from input and drains any non-string JSON value via [`StrictIgnored`] into `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StrictLenientStr<'de>(pub Option<Cow<'de, str>>);

impl StrictLenientStr<'_> {
    #[inline]
    pub fn into_string(self) -> Option<String> {
        self.0.map(Cow::into_owned)
    }
}

impl_strict_lenient!('de, StrictLenientStr<'de>, {
    fn visit_unit<E: de::Error>(self) -> Result<StrictLenientStr<'de>, E> { Ok(StrictLenientStr(None)) }
    fn visit_none<E: de::Error>(self) -> Result<StrictLenientStr<'de>, E> { Ok(StrictLenientStr(None)) }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<StrictLenientStr<'de>, E> { Ok(StrictLenientStr(None)) }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<StrictLenientStr<'de>, E> { Ok(StrictLenientStr(None)) }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<StrictLenientStr<'de>, E> { Ok(StrictLenientStr(None)) }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<StrictLenientStr<'de>, E> { Ok(StrictLenientStr(None)) }
    fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<StrictLenientStr<'de>, E> {
        Ok(StrictLenientStr(Some(Cow::Borrowed(v))))
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<StrictLenientStr<'de>, E> {
        Ok(StrictLenientStr(Some(Cow::Owned(v.to_owned()))))
    }
    fn visit_string<E: de::Error>(self, v: String) -> Result<StrictLenientStr<'de>, E> {
        Ok(StrictLenientStr(Some(Cow::Owned(v))))
    }
});

/// Strictly validating lenient owned JSON string: accepts JSON strings and drains any non-string
/// JSON value via [`StrictIgnored`] into `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StrictLenientString(pub Option<String>);

impl_strict_lenient!('de, StrictLenientString, {
    fn visit_unit<E: de::Error>(self) -> Result<StrictLenientString, E> { Ok(StrictLenientString(None)) }
    fn visit_none<E: de::Error>(self) -> Result<StrictLenientString, E> { Ok(StrictLenientString(None)) }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<StrictLenientString, E> { Ok(StrictLenientString(None)) }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<StrictLenientString, E> { Ok(StrictLenientString(None)) }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<StrictLenientString, E> { Ok(StrictLenientString(None)) }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<StrictLenientString, E> { Ok(StrictLenientString(None)) }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<StrictLenientString, E> {
        Ok(StrictLenientString(Some(v.to_owned())))
    }
    fn visit_string<E: de::Error>(self, v: String) -> Result<StrictLenientString, E> {
        Ok(StrictLenientString(Some(v)))
    }
});
