//! Canonical strictly validating lenient JSON container helpers shared across wire decoders:
//! [`strict_map!`], [`SeqItem`] (aliased as [`SeqElement`]), [`StrictSeq`], [`StrictOptSeq`],
//! [`DataList`], [`OptDataList`], and [`StrictStringItem`].
//!
//! All containers drain unexpected JSON value shapes through [`StrictIgnored`],
//! [`strict_drain_seq`], and [`strict_drain_map`] so unread payloads allocate zero
//! `serde_json::Value` DOM nodes while preserving strict RFC 8259 syntax and lone-surrogate
//! validation.

use std::marker::PhantomData;

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

use super::{KeyStr, StrictIgnored, StrictLenientString, lenient_arms, strict_drain_map};

/// Implements `serde::de::Deserialize` for a JSON-object type, draining non-object JSON values
/// strictly via [`strict_drain_seq`] and returning `$default`.
#[macro_export]
macro_rules! strict_map {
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
                        $crate::json::lenient::strict_drain_seq(seq)?;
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
pub use crate::strict_map;

/// Wire array element decoded strictly into an optional typed output.
pub trait SeqItem: Sized {
    type Out;
    fn into_out(self) -> Option<Self::Out>;
}

/// Alias for [`SeqItem`] used by filesystem wire decoders.
pub use SeqItem as SeqElement;

/// Strictly validates a JSON array of `I` elements; non-arrays drain strictly into an empty `Vec`.
pub struct StrictSeq<I: SeqItem>(pub Vec<I::Out>, PhantomData<fn() -> I>);

impl<'de, I: SeqItem + Deserialize<'de>> Deserialize<'de> for StrictSeq<I> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<I>(PhantomData<fn() -> I>);
        impl<'de, I: SeqItem + Deserialize<'de>> Visitor<'de> for V<I> {
            lenient_arms!(StrictSeq<I>, StrictSeq(Vec::new(), PhantomData));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<StrictSeq<I>, A::Error> {
                strict_drain_map(map)?;
                Ok(StrictSeq(Vec::new(), PhantomData))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<StrictSeq<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<I>()? {
                    if let Some(v) = item.into_out() {
                        out.push(v);
                    }
                }
                Ok(StrictSeq(out, PhantomData))
            }
        }
        d.deserialize_any(V::<I>(PhantomData))
    }
}

/// Strictly validates a JSON array of `I` elements; non-arrays drain strictly into `None`.
pub struct StrictOptSeq<I: SeqItem>(pub Option<Vec<I::Out>>, PhantomData<fn() -> I>);

impl<'de, I: SeqItem + Deserialize<'de>> Deserialize<'de> for StrictOptSeq<I> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<I>(PhantomData<fn() -> I>);
        impl<'de, I: SeqItem + Deserialize<'de>> Visitor<'de> for V<I> {
            lenient_arms!(StrictOptSeq<I>, StrictOptSeq(None, PhantomData));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<StrictOptSeq<I>, A::Error> {
                strict_drain_map(map)?;
                Ok(StrictOptSeq(None, PhantomData))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<StrictOptSeq<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<I>()? {
                    if let Some(v) = item.into_out() {
                        out.push(v);
                    }
                }
                Ok(StrictOptSeq(Some(out), PhantomData))
            }
        }
        d.deserialize_any(V::<I>(PhantomData))
    }
}

/// Decodes either a top-level JSON array (`[...]`) or an object envelope (`{"data": [...]}`),
/// returning an empty `Vec` on any non-list shape.
pub struct DataList<I: SeqItem>(pub Vec<I::Out>, PhantomData<fn() -> I>);

impl<'de, I: SeqItem + Deserialize<'de>> Deserialize<'de> for DataList<I> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<I>(PhantomData<fn() -> I>);
        impl<'de, I: SeqItem + Deserialize<'de>> Visitor<'de> for V<I> {
            lenient_arms!(DataList<I>, DataList(Vec::new(), PhantomData));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<DataList<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<I>()? {
                    if let Some(v) = item.into_out() {
                        out.push(v);
                    }
                }
                Ok(DataList(out, PhantomData))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<DataList<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        out = map.next_value::<StrictSeq<I>>()?.0;
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(DataList(out, PhantomData))
            }
        }
        d.deserialize_any(V::<I>(PhantomData))
    }
}

/// Decodes either a top-level JSON array (`[...]`) or an object envelope (`{"data": [...]}`),
/// returning `None` when neither a top-level array nor a `"data"` array is present.
pub struct OptDataList<I: SeqItem>(pub Option<Vec<I::Out>>, PhantomData<fn() -> I>);

impl<'de, I: SeqItem + Deserialize<'de>> Deserialize<'de> for OptDataList<I> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<I>(PhantomData<fn() -> I>);
        impl<'de, I: SeqItem + Deserialize<'de>> Visitor<'de> for V<I> {
            lenient_arms!(OptDataList<I>, OptDataList(None, PhantomData));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<OptDataList<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<I>()? {
                    if let Some(v) = item.into_out() {
                        out.push(v);
                    }
                }
                Ok(OptDataList(Some(out), PhantomData))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OptDataList<I>, A::Error> {
                let mut out = None;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        out = map.next_value::<StrictOptSeq<I>>()?.0;
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(OptDataList(out, PhantomData))
            }
        }
        d.deserialize_any(V::<I>(PhantomData))
    }
}

/// [`SeqItem`] wrapper around [`StrictLenientString`] for string arrays.
pub struct StrictStringItem(pub Option<String>);

impl SeqItem for StrictStringItem {
    type Out = String;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

impl<'de> Deserialize<'de> for StrictStringItem {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self(StrictLenientString::deserialize(d)?.0))
    }
}
