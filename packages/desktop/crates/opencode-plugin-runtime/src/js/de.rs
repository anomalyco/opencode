//! Direct Serde [`Deserializer`] over borrowed [`Data`].
//!
//! Eliminates the intermediate [`serde_json::Value`] heap tree previously allocated by
//! `Data::to_json()` before deserializing plugin host arguments and callback payloads, while
//! matching `Data::to_json()` followed by `&serde_json::Value` deserialization (mapping
//! `Data::Nil` and non-finite `Data::Number` to `null`, emitting `Data::Bytes` as a sequence of
//! unsigned byte values, borrowing `&str` keys and values directly, and rejecting the 128th
//! nested container to match `serde_json`'s text parser).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, btree_map};
use std::slice;

use rune_psychoscript::Data;
use serde::de::value::BorrowedStrDeserializer;
use serde::de::{
    self, Deserialize, DeserializeOwned, DeserializeSeed, EnumAccess, MapAccess,
    SeqAccess, Unexpected, VariantAccess, Visitor,
};
use serde::{Deserializer, forward_to_deserialize_any};

/// Maximum container nesting depth matching `serde_json`'s text parser: the 128th nested
/// container is rejected with `"recursion limit exceeded"` (allowing up to 127 nested containers;
/// `Data::from_val` already caps live JS values at 64, while `&serde_json::Value` has no guard).
const MAX_DEPTH: u8 = 128;

/// Deserializes `data` directly into `T` without materializing an intermediate `serde_json::Value`.
pub(super) fn deserialize_data<T: DeserializeOwned>(data: &Data) -> Result<T, serde_json::Error> {
    T::deserialize(DataDeserializer { data, depth: 0 })
}

struct DataDeserializer<'de> {
    data: &'de Data,
    depth: u8,
}

impl<'de> Deserializer<'de> for DataDeserializer<'de> {
    type Error = serde_json::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.data {
            Data::Nil => visitor.visit_unit(),
            Data::Bool(b) => visitor.visit_bool(*b),
            Data::Integer(i) => match u64::try_from(*i) {
                Ok(u) => visitor.visit_u64(u),
                Err(_) => visitor.visit_i64(*i),
            },
            Data::Number(n) if n.is_finite() => visitor.visit_f64(*n),
            Data::Number(_) => visitor.visit_unit(),
            Data::String(s) => visitor.visit_borrowed_str(s),
            Data::Bytes(bytes) => visit_bytes(bytes, self.depth, visitor),
            Data::List(items) => visit_list(items, self.depth, visitor),
            Data::Map(fields) => visit_map(fields, self.depth, visitor),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.data {
            Data::Nil => visitor.visit_none(),
            Data::Number(n) if !n.is_finite() => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    #[inline]
    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match self.data {
            Data::String(variant) => {
                visitor.visit_enum(DataEnum { variant, value: None, depth: self.depth })
            }
            Data::Map(fields) => {
                let depth = next_depth(self.depth)?;
                let mut iter = fields.iter();
                let Some((variant, value)) = iter.next() else {
                    return Err(single_key_map_err());
                };
                if iter.next().is_some() {
                    return Err(single_key_map_err());
                }
                visitor.visit_enum(DataEnum { variant, value: Some(value), depth })
            }
            other => Err(de::Error::invalid_type(unexpected(other), &"string or map")),
        }
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.data {
            Data::String(s) => visitor.visit_borrowed_str(s.as_str()),
            other => Err(de::Error::invalid_type(unexpected(other), &visitor)),
        }
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct map struct
    }
}

struct DataSeq<'de> {
    iter: slice::Iter<'de, Data>,
    depth: u8,
}

impl<'de> SeqAccess<'de> for DataSeq<'de> {
    type Error = serde_json::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        match self.iter.next() {
            Some(data) => seed.deserialize(DataDeserializer { data, depth: self.depth }).map(Some),
            None => Ok(None),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.len())
    }
}

struct DataBytesSeq<'de> {
    iter: slice::Iter<'de, u8>,
}

impl<'de> SeqAccess<'de> for DataBytesSeq<'de> {
    type Error = serde_json::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        match self.iter.next() {
            Some(&byte) => seed.deserialize(ByteDeserializer(byte)).map(Some),
            None => Ok(None),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.len())
    }
}

struct ByteDeserializer(u8);

impl<'de> Deserializer<'de> for ByteDeserializer {
    type Error = serde_json::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u64(u64::from(self.0))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    #[inline]
    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Self::Error> {
        Err(de::Error::invalid_type(Unexpected::Unsigned(u64::from(self.0)), &"string or map"))
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        Err(de::Error::invalid_type(Unexpected::Unsigned(u64::from(self.0)), &visitor))
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct map struct
    }
}

struct DataMap<'de> {
    iter: btree_map::Iter<'de, String, Data>,
    value: Option<&'de Data>,
    depth: u8,
}

impl<'de> MapAccess<'de> for DataMap<'de> {
    type Error = serde_json::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        match self.iter.next() {
            Some((key, value)) => {
                self.value = Some(value);
                seed.deserialize(DataMapKey(key)).map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        match self.value.take() {
            Some(data) => seed.deserialize(DataDeserializer { data, depth: self.depth }),
            None => Err(missing_map_value_err()),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.len())
    }
}

struct DataMapKey<'de>(&'de str);

macro_rules! deserialize_numeric_key {
    ($($method:ident),* $(,)?) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
                let bytes = self.0.as_bytes();
                if !matches!(bytes.first(), Some(b'0'..=b'9' | b'-'))
                    || bytes.last().is_some_and(u8::is_ascii_whitespace)
                {
                    return Err(expected_numeric_key_err());
                }
                let mut json_de = serde_json::Deserializer::from_str(self.0);
                let value = Deserializer::$method(&mut json_de, visitor)?;
                if json_de.end().is_err() {
                    return Err(expected_numeric_key_err());
                }
                Ok(value)
            }
        )*
    };
}

impl<'de> Deserializer<'de> for DataMapKey<'de> {
    type Error = serde_json::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_borrowed_str(self.0)
    }

    deserialize_numeric_key!(
        deserialize_i8,
        deserialize_i16,
        deserialize_i32,
        deserialize_i64,
        deserialize_i128,
        deserialize_u8,
        deserialize_u16,
        deserialize_u32,
        deserialize_u64,
        deserialize_u128,
        deserialize_f32,
        deserialize_f64,
    );

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            "true" => visitor.visit_bool(true),
            "false" => visitor.visit_bool(false),
            other => Err(de::Error::invalid_type(Unexpected::Str(other), &visitor)),
        }
    }

    #[inline]
    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        // Object keys in `Data::Map` are always strings, never null.
        visitor.visit_some(self)
    }

    #[inline]
    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        BorrowedStrDeserializer::new(self.0).deserialize_enum(name, variants, visitor)
    }

    forward_to_deserialize_any! {
        char str string bytes byte_buf unit unit_struct seq tuple tuple_struct
        map struct identifier ignored_any
    }
}

struct DataEnum<'de> {
    variant: &'de str,
    value: Option<&'de Data>,
    depth: u8,
}

impl<'de> EnumAccess<'de> for DataEnum<'de> {
    type Error = serde_json::Error;
    type Variant = DataVariant<'de>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        seed.deserialize(BorrowedStrDeserializer::new(self.variant))
            .map(|variant| (variant, DataVariant { value: self.value, depth: self.depth }))
    }
}

struct DataVariant<'de> {
    value: Option<&'de Data>,
    depth: u8,
}

impl<'de> VariantAccess<'de> for DataVariant<'de> {
    type Error = serde_json::Error;

    fn unit_variant(self) -> Result<(), Self::Error> {
        match self.value {
            Some(data) => Deserialize::deserialize(DataDeserializer { data, depth: self.depth }),
            None => Ok(()),
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        match self.value {
            Some(data) => seed.deserialize(DataDeserializer { data, depth: self.depth }),
            None => Err(de::Error::invalid_type(Unexpected::UnitVariant, &"newtype variant")),
        }
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match self.value {
            Some(Data::List(items)) if items.is_empty() => {
                check_depth(self.depth)?;
                visitor.visit_unit()
            }
            Some(Data::List(items)) => visit_list(items, self.depth, visitor),
            Some(Data::Bytes(bytes)) if bytes.is_empty() => {
                check_depth(self.depth)?;
                visitor.visit_unit()
            }
            Some(Data::Bytes(bytes)) => visit_bytes(bytes, self.depth, visitor),
            Some(other) => Err(de::Error::invalid_type(unexpected(other), &"tuple variant")),
            None => Err(de::Error::invalid_type(Unexpected::UnitVariant, &"tuple variant")),
        }
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match self.value {
            Some(Data::Map(fields)) => visit_map(fields, self.depth, visitor),
            Some(other) => Err(de::Error::invalid_type(unexpected(other), &"struct variant")),
            None => Err(de::Error::invalid_type(Unexpected::UnitVariant, &"struct variant")),
        }
    }
}

fn visit_list<'de, V: Visitor<'de>>(
    items: &'de [Data],
    depth: u8,
    visitor: V,
) -> Result<V::Value, serde_json::Error> {
    let mut seq = DataSeq { iter: items.iter(), depth: next_depth(depth)? };
    let value = visitor.visit_seq(&mut seq)?;
    if seq.iter.next().is_none() {
        Ok(value)
    } else {
        Err(de::Error::invalid_length(items.len(), &"fewer elements in array"))
    }
}

fn visit_bytes<'de, V: Visitor<'de>>(
    bytes: &'de [u8],
    depth: u8,
    visitor: V,
) -> Result<V::Value, serde_json::Error> {
    check_depth(depth)?;
    let mut seq = DataBytesSeq { iter: bytes.iter() };
    let value = visitor.visit_seq(&mut seq)?;
    if seq.iter.next().is_none() {
        Ok(value)
    } else {
        Err(de::Error::invalid_length(bytes.len(), &"fewer elements in array"))
    }
}

fn visit_map<'de, V: Visitor<'de>>(
    fields: &'de BTreeMap<String, Data>,
    depth: u8,
    visitor: V,
) -> Result<V::Value, serde_json::Error> {
    let mut map = DataMap { iter: fields.iter(), value: None, depth: next_depth(depth)? };
    let value = visitor.visit_map(&mut map)?;
    if map.iter.next().is_none() {
        Ok(value)
    } else {
        Err(de::Error::invalid_length(fields.len(), &"fewer elements in map"))
    }
}

#[inline]
fn check_depth(depth: u8) -> Result<(), serde_json::Error> {
    if depth + 1 >= MAX_DEPTH { Err(recursion_limit_err()) } else { Ok(()) }
}

#[inline]
fn next_depth(depth: u8) -> Result<u8, serde_json::Error> {
    check_depth(depth)?;
    Ok(depth + 1)
}

#[cold]
fn unexpected(data: &Data) -> Unexpected<'_> {
    match data {
        Data::Nil => Unexpected::Unit,
        Data::Bool(b) => Unexpected::Bool(*b),
        Data::Integer(i) => match u64::try_from(*i) {
            Ok(u) => Unexpected::Unsigned(u),
            Err(_) => Unexpected::Signed(*i),
        },
        Data::Number(n) if n.is_finite() => Unexpected::Float(*n),
        Data::Number(_) => Unexpected::Unit,
        Data::String(s) => Unexpected::Str(s),
        Data::Bytes(_) | Data::List(_) => Unexpected::Seq,
        Data::Map(_) => Unexpected::Map,
    }
}

#[cold]
#[inline(never)]
fn recursion_limit_err() -> serde_json::Error {
    de::Error::custom("recursion limit exceeded")
}

#[cold]
#[inline(never)]
fn single_key_map_err() -> serde_json::Error {
    de::Error::invalid_value(Unexpected::Map, &"map with a single key")
}

#[cold]
#[inline(never)]
fn missing_map_value_err() -> serde_json::Error {
    de::Error::custom("value is missing")
}

#[cold]
#[inline(never)]
fn expected_numeric_key_err() -> serde_json::Error {
    de::Error::custom("invalid value: expected key to be a number in quotes")
}
