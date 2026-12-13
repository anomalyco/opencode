//! Fast 64-bit hash helper, zero-allocation streaming JSON scalar/key visitors (`Atom`, `KeyStr`),
//! and lenient non-container visitor macros for OpenCode message parts, tool scanners, and
//! discarded `native.*` histories: unexpected field value types drain cleanly via `IgnoredAny`
//! without aborting page decoding, while syntax errors still fail with `serde_json::Error`.

use std::borrow::Cow;
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::model::TextPhase;

#[inline]
pub(in crate::model) fn hash64(val: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    val.hash(&mut h);
    h.finish()
}

pub(in crate::model) fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

pub(in crate::model) fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

macro_rules! lenient_arms {
    ($ty:ty, $default:expr) => {
        type Value = $ty;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("any JSON")
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<$ty, E> { Ok($default) }
        fn visit_none<E: serde::de::Error>(self) -> Result<$ty, E> { Ok($default) }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<$ty, E> { Ok($default) }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<$ty, E> { Ok($default) }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<$ty, E> { Ok($default) }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<$ty, E> { Ok($default) }
        fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<$ty, E> { Ok($default) }
    };
}
pub(in crate::model) use lenient_arms;

macro_rules! map_visitor {
    ($lt:lifetime, $ty:ty, $default:expr, |$map:ident| $body:block) => {
        impl<$lt> serde::de::Deserialize<$lt> for $ty {
            fn deserialize<D: serde::de::Deserializer<$lt>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<$lt> serde::de::Visitor<$lt> for V {
                    $crate::model::parse::lenient::lenient_arms!($ty, $default);
                    fn visit_seq<A: serde::de::SeqAccess<$lt>>(self, seq: A) -> Result<$ty, A::Error> {
                        $crate::model::parse::lenient::drain_seq(seq)?;
                        Ok($default)
                    }
                    fn visit_map<A: serde::de::MapAccess<$lt>>(self, mut $map: A) -> Result<$ty, A::Error> $body
                }
                d.deserialize_any(V)
            }
        }
    };
}
pub(in crate::model) use map_visitor;

macro_rules! seq_visitor {
    ($lt:lifetime, $ty:ty, $default:expr, |$seq:ident| $body:block) => {
        impl<$lt> serde::de::Deserialize<$lt> for $ty {
            fn deserialize<D: serde::de::Deserializer<$lt>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<$lt> serde::de::Visitor<$lt> for V {
                    $crate::model::parse::lenient::lenient_arms!($ty, $default);
                    fn visit_map<A: serde::de::MapAccess<$lt>>(self, map: A) -> Result<$ty, A::Error> {
                        $crate::model::parse::lenient::drain_map(map)?;
                        Ok($default)
                    }
                    fn visit_seq<A: serde::de::SeqAccess<$lt>>(self, mut $seq: A) -> Result<$ty, A::Error> $body
                }
                d.deserialize_any(V)
            }
        }
    };
}
pub(in crate::model) use seq_visitor;

pub(in crate::model) enum Atom<'de> {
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
    pub(in crate::model) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_ref()),
            _ => None,
        }
    }

    #[inline]
    pub(in crate::model) fn into_cow(self) -> Option<Cow<'de, str>> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    #[inline]
    pub(in crate::model) fn into_string(self) -> Option<String> {
        self.into_cow().map(Cow::into_owned)
    }

    #[inline]
    pub(in crate::model) fn into_boxed_str(self) -> Option<Box<str>> {
        self.into_string().map(String::into_boxed_str)
    }

    #[inline]
    pub(in crate::model) fn as_bool(&self) -> Option<bool> {
        match *self {
            Self::Bool(b) => Some(b),
            _ => None,
        }
    }

    #[inline]
    pub(in crate::model) fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::I64(i) => Some(i),
            Self::U64(u) => i64::try_from(u).ok(),
            _ => None,
        }
    }

    #[inline]
    pub(in crate::model) fn as_u64(&self) -> Option<u64> {
        match *self {
            Self::U64(u) => Some(u),
            Self::I64(i) => u64::try_from(i).ok(),
            _ => None,
        }
    }

    #[inline]
    pub(in crate::model) fn as_count(&self) -> Option<u64> {
        match *self {
            Self::U64(u) => Some(u),
            Self::I64(i) => Some(if i >= 0 { i as u64 } else { 0 }),
            Self::F64(f) => Some(if f.is_finite() && f >= 0.0 { f as u64 } else { 0 }),
            _ => None,
        }
    }

    #[inline]
    pub(in crate::model) fn seq_len(&self) -> Option<usize> {
        match *self {
            Self::Seq(n) => Some(n),
            _ => None,
        }
    }

    #[inline]
    pub(in crate::model) fn is_null(&self) -> bool {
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

pub(in crate::model) struct KeyStr<'a>(pub(in crate::model) Cow<'a, str>);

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

#[derive(Default)]
pub(super) struct WireCompactionNative(pub(super) bool);
map_visitor!('de, WireCompactionNative, WireCompactionNative(false), |map| {
    let mut has = false;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "messages" {
            has = !map.next_value::<Atom<'de>>()?.is_null();
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(WireCompactionNative(has))
});

#[derive(Default)]
pub(super) struct WirePartNative(pub(super) Option<TextPhase>);
map_visitor!('de, WirePartNative, WirePartNative(None), |map| {
    let mut phase = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "phase" {
            phase = map.next_value::<Atom<'de>>()?.as_str().and_then(TextPhase::from_str);
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(WirePartNative(phase))
});
