//! Direct serde bridge between contract types and psychoscript's [`HostValue`], with no intermediate JSON tree.
//!
//! - Rust -> script ([`to_host`]): `Option::None` becomes `HostValue::Undefined` and is omitted from objects and maps;
//!   JSON `null` (`serialize_unit`) stays `HostValue::Null`. Fails as it builds once the value passes what crosses
//!   into the VM ([`super::vm`]), so a read past it is never built whole. [`to_val`] then makes it in the run.
//! - Script -> host ([`Crossing::copy`]): reads the program's value in place and copies it within the crossing bounds,
//!   so a shared DAG or a sparse array is refused before it is built whole.
//! - Script -> Rust ([`from_host`]): enforces parts ([`parts_limit`]), text byte, and nesting depth ([`MAX_DEPTH`])
//!   budgets directly on [`HostValue`], charging skipped/ignored values so nothing bypasses the bounds.

use std::fmt;

use psychoscript::{HostCtx, HostString, HostValue, Val};
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, EnumAccess, IntoDeserializer, MapAccess, SeqAccess,
    VariantAccess, Visitor,
};
use serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
    SerializeTupleStruct, SerializeTupleVariant, Serializer,
};

const VALUES_A_NODE: u64 = 16;

/// How deep a value's containers may nest: twice the layout depth ([`crate::reconcile::MAX_DEPTH`]).
pub(crate) const MAX_DEPTH: usize = 2 * crate::reconcile::MAX_DEPTH as usize;

/// Exact-integer bound for JavaScript IEEE-754 doubles (`Number.MAX_SAFE_INTEGER`).
const MAX_SAFE_INT: f64 = 9_007_199_254_740_991.0;

/// Current parts limit from this thread's plugin limits ([`crate::limits::get`]).
pub(crate) fn parts_limit() -> usize {
    crate::limits::get().nodes.saturating_mul(VALUES_A_NODE).min(usize::MAX as u64) as usize
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Limit(String),
    Message(String),
}

impl Error {
    #[cfg(test)]
    pub(crate) fn is_limit(&self) -> bool {
        matches!(self, Self::Limit(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Limit(reason) | Self::Message(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for Error {}

impl ser::Error for Error {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self::Message(message.to_string())
    }
}

impl de::Error for Error {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self::Message(message.to_string())
    }
}

pub(crate) fn to_host<T: Serialize + ?Sized>(value: &T) -> Result<HostValue, Error> {
    let nodes = parts_limit().saturating_add(super::vm::VALUE_NODES_SLACK);
    let mut budget = Budget::new(nodes, super::vm::VALUE_STRING_BYTES as u64, MAX_DEPTH);
    value.serialize(HostSerializer(&mut budget))
}

pub(crate) fn from_host<T: DeserializeOwned>(value: &HostValue) -> Result<T, Error> {
    let mut budget = Budget::new(parts_limit(), crate::limits::get().plugin_content, MAX_DEPTH);
    T::deserialize(HostDeserializer { value, budget: &mut budget, depth: 0 })
}

/// One host call's arguments as they cross: [`to_host`]'s parts and text, nested as deep as a value and the call's
/// envelope, and the containers the copy is inside.
pub(crate) struct Crossing {
    budget: Budget,
    path: Vec<u64>,
}

/// Containers deeper than this are told apart by identity, so a circular value fails as one; the shallow ones of an
/// ordinary value cost no lookup.
const TRACKED: usize = 16;

/// Why a value did not cross: a bound or a kind that cannot ([`Error`]), or what a getter threw, as it threw it.
pub(crate) enum Uncopied<'a> {
    Refused(Error),
    Threw(Val<'a>),
}

impl From<Error> for Uncopied<'_> {
    fn from(error: Error) -> Self {
        Self::Refused(error)
    }
}

pub(crate) fn crossing() -> Crossing {
    let nodes = parts_limit().saturating_add(super::vm::VALUE_NODES_SLACK);
    let budget = Budget::new(nodes, super::vm::VALUE_STRING_BYTES as u64, super::vm::VALUE_DEPTH);
    Crossing { budget, path: Vec::new() }
}

impl Crossing {
    /// Copies the program's `value` for the host, charging each part as it reads it. Program getters run as the
    /// program reads them; a function, a symbol or a circular value cannot cross.
    pub(crate) fn copy<'a>(
        &mut self,
        ctx: &mut HostCtx<'a>,
        value: Val<'a>,
        depth: usize,
    ) -> Result<HostValue, Uncopied<'a>> {
        self.budget.charge()?;
        if value.is_undefined() {
            return Ok(HostValue::Undefined);
        }
        if value.is_null() {
            return Ok(HostValue::Null);
        }
        if let Some(b) = value.as_bool() {
            return Ok(HostValue::Bool(b));
        }
        if let Some(n) = value.as_f64() {
            return Ok(HostValue::Number(n));
        }
        if let Some(text) = ctx.text(value) {
            self.budget.charge_bytes(text.len())?;
            return Ok(HostValue::String(HostString::from(text.into_owned())));
        }
        let kind = ctx.type_of(value);
        if kind != "object" {
            return Err(Error::Message(format!("a {kind} cannot cross to the host")).into());
        }
        if let Some(bytes) = ctx.bytes(value) {
            self.budget.charge_bytes(bytes.len())?;
            return Ok(HostValue::Bytes(bytes.to_vec()));
        }
        let next = self.budget.enter(depth)?;
        let identity = if depth >= TRACKED { ctx.object_id(value) } else { None };
        if let Some(id) = identity {
            if self.path.contains(&id) {
                return Err(Error::Message("a circular value cannot cross to the host".to_owned()).into());
            }
            self.path.push(id);
        }
        let copied = match ctx.is_array(value) {
            true => self.items(ctx, value, next)?,
            false => self.fields(ctx, value, next)?,
        };
        if identity.is_some() {
            self.path.pop();
        }
        Ok(copied)
    }

    fn items<'a>(&mut self, ctx: &mut HostCtx<'a>, array: Val<'a>, depth: usize) -> Result<HostValue, Uncopied<'a>> {
        let len = ctx.get(array, "length").map_err(Uncopied::Threw)?.as_f64().unwrap_or(0.0);
        self.budget.check_room(len as usize)?;
        let mut items = Vec::with_capacity(len as usize);
        for at in 0..len as u32 {
            let item = ctx.get_index(array, at).map_err(Uncopied::Threw)?;
            items.push(Some(self.copy(ctx, item, depth)?));
        }
        Ok(HostValue::Array(items))
    }

    fn fields<'a>(&mut self, ctx: &mut HostCtx<'a>, object: Val<'a>, depth: usize) -> Result<HostValue, Uncopied<'a>> {
        let (mut fields, mut over) = (Vec::new(), None);
        let budget = &mut self.budget;
        let walked = ctx.for_each_own(object, |key, field| {
            match budget.charge().and_then(|()| budget.charge_bytes(key.len())) {
                Ok(()) => {
                    fields.push((HostString::from(key), field));
                    Ok(())
                }
                Err(error) => {
                    over = Some(error);
                    Err(Val::undefined())
                }
            }
        });
        if let Some(error) = over {
            return Err(error.into());
        }
        walked.map_err(Uncopied::Threw)?;
        let mut entries = Vec::with_capacity(fields.len());
        for (key, field) in fields {
            entries.push((key, self.copy(ctx, field, depth)?));
        }
        Ok(HostValue::Object(entries))
    }
}

/// Makes `value`, as [`to_host`] builds it, in the run.
pub(crate) fn to_val<'a>(ctx: &mut HostCtx<'a>, value: &HostValue) -> Result<Val<'a>, Val<'a>> {
    build_val(ctx, value, false)
}

/// As [`to_val`], deep-freezing every array and object it creates so cached snapshots cannot be mutated.
pub(crate) fn to_val_frozen<'a>(ctx: &mut HostCtx<'a>, value: &HostValue) -> Result<Val<'a>, Val<'a>> {
    build_val(ctx, value, true)
}

fn build_val<'a>(ctx: &mut HostCtx<'a>, value: &HostValue, freeze: bool) -> Result<Val<'a>, Val<'a>> {
    Ok(match value {
        HostValue::Null => Val::null(),
        HostValue::Bool(b) => Val::bool(*b),
        HostValue::Number(n) => Val::num(*n),
        HostValue::String(s) => ctx.string(&s.to_string_lossy()),
        HostValue::Bytes(b) => ctx.new_bytes(b),
        HostValue::Array(items) => {
            let mut made = Vec::with_capacity(items.len());
            for item in items {
                made.push(item.as_ref().map_or(Ok(Val::undefined()), |item| build_val(ctx, item, freeze))?);
            }
            let array = ctx.array(&made);
            if freeze {
                ctx.freeze(array);
            }
            array
        }
        HostValue::Object(fields) => {
            let object = ctx.object();
            for (key, field) in fields {
                let field = build_val(ctx, field, freeze)?;
                ctx.set(object, &key.to_string_lossy(), field)?;
            }
            if freeze {
                ctx.freeze(object);
            }
            object
        }
        _ => Val::undefined(),
    })
}

// --- Serializer ---

macro_rules! ser_numbers {
    ($($method:ident($ty:ty)),* $(,)?) => {
        $(
            fn $method(self, v: $ty) -> Result<HostValue, Error> {
                Ok(HostValue::Number(v as f64))
            }
        )*
    };
}

/// Builds a [`HostValue`], charging each element and each string's bytes to its budget.
struct HostSerializer<'a>(&'a mut Budget);

impl<'a> Serializer for HostSerializer<'a> {
    type Ok = HostValue;
    type Error = Error;
    type SerializeSeq = SeqSer<'a>;
    type SerializeTuple = SeqSer<'a>;
    type SerializeTupleStruct = SeqSer<'a>;
    type SerializeTupleVariant = SeqSer<'a>;
    type SerializeMap = ObjectSer<'a>;
    type SerializeStruct = ObjectSer<'a>;
    type SerializeStructVariant = ObjectSer<'a>;

    fn serialize_bool(self, v: bool) -> Result<HostValue, Error> {
        Ok(HostValue::Bool(v))
    }

    ser_numbers!(
        serialize_i8(i8),
        serialize_i16(i16),
        serialize_i32(i32),
        serialize_i64(i64),
        serialize_i128(i128),
        serialize_u8(u8),
        serialize_u16(u16),
        serialize_u32(u32),
        serialize_u64(u64),
        serialize_u128(u128),
        serialize_f32(f32),
        serialize_f64(f64),
    );

    fn serialize_char(self, v: char) -> Result<HostValue, Error> {
        self.0.charge_bytes(v.len_utf8())?;
        Ok(HostValue::String(HostString::from(v.to_string())))
    }

    fn serialize_str(self, v: &str) -> Result<HostValue, Error> {
        self.0.charge_bytes(v.len())?;
        Ok(HostValue::String(HostString::from(v)))
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<HostValue, Error> {
        self.0.charge_bytes(v.len())?;
        Ok(HostValue::Bytes(v.to_vec()))
    }

    fn serialize_none(self) -> Result<HostValue, Error> {
        Ok(HostValue::Undefined)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<HostValue, Error> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<HostValue, Error> {
        Ok(HostValue::Null)
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<HostValue, Error> {
        Ok(HostValue::Null)
    }

    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result<HostValue, Error> {
        Ok(HostValue::String(HostString::from(variant)))
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _: &'static str, value: &T) -> Result<HostValue, Error> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<HostValue, Error> {
        Ok(HostValue::Object(vec![(HostString::from(variant), value.serialize(self)?)]))
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<SeqSer<'a>, Error> {
        SeqSer::new(self.0, None, len.unwrap_or(0))
    }

    fn serialize_tuple(self, len: usize) -> Result<SeqSer<'a>, Error> {
        SeqSer::new(self.0, None, len)
    }

    fn serialize_tuple_struct(self, _: &'static str, len: usize) -> Result<SeqSer<'a>, Error> {
        SeqSer::new(self.0, None, len)
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<SeqSer<'a>, Error> {
        SeqSer::new(self.0, Some(variant), len)
    }

    fn serialize_map(self, len: Option<usize>) -> Result<ObjectSer<'a>, Error> {
        ObjectSer::new(self.0, None, len.unwrap_or(0))
    }

    fn serialize_struct(self, _: &'static str, len: usize) -> Result<ObjectSer<'a>, Error> {
        ObjectSer::new(self.0, None, len)
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<ObjectSer<'a>, Error> {
        ObjectSer::new(self.0, Some(variant), len)
    }
}

struct SeqSer<'a> {
    budget: &'a mut Budget,
    variant: Option<&'static str>,
    items: Vec<Option<HostValue>>,
}

impl<'a> SeqSer<'a> {
    fn new(budget: &'a mut Budget, variant: Option<&'static str>, cap: usize) -> Result<Self, Error> {
        budget.check_room(cap)?;
        Ok(Self { budget, variant, items: Vec::with_capacity(cap) })
    }

    fn push<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.budget.charge()?;
        self.items.push(Some(value.serialize(HostSerializer(&mut *self.budget))?));
        Ok(())
    }

    fn finish(self) -> HostValue {
        let array = HostValue::Array(self.items);
        match self.variant {
            Some(variant) => HostValue::Object(vec![(HostString::from(variant), array)]),
            None => array,
        }
    }
}

impl SerializeSeq for SeqSer<'_> {
    type Ok = HostValue;
    type Error = Error;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.push(value)
    }
    fn end(self) -> Result<HostValue, Error> {
        Ok(self.finish())
    }
}

impl SerializeTuple for SeqSer<'_> {
    type Ok = HostValue;
    type Error = Error;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.push(value)
    }
    fn end(self) -> Result<HostValue, Error> {
        Ok(self.finish())
    }
}

impl SerializeTupleStruct for SeqSer<'_> {
    type Ok = HostValue;
    type Error = Error;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.push(value)
    }
    fn end(self) -> Result<HostValue, Error> {
        Ok(self.finish())
    }
}

impl SerializeTupleVariant for SeqSer<'_> {
    type Ok = HostValue;
    type Error = Error;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.push(value)
    }
    fn end(self) -> Result<HostValue, Error> {
        Ok(self.finish())
    }
}

struct ObjectSer<'a> {
    budget: &'a mut Budget,
    variant: Option<&'static str>,
    entries: Vec<(HostString, HostValue)>,
    key: Option<HostString>,
}

impl<'a> ObjectSer<'a> {
    fn new(budget: &'a mut Budget, variant: Option<&'static str>, cap: usize) -> Result<Self, Error> {
        budget.check_room(cap)?;
        Ok(Self { budget, variant, entries: Vec::with_capacity(cap), key: None })
    }

    fn insert<T: Serialize + ?Sized>(&mut self, key: HostString, value: &T) -> Result<(), Error> {
        self.budget.charge()?;
        let val = value.serialize(HostSerializer(&mut *self.budget))?;
        if !matches!(val, HostValue::Undefined) {
            self.entries.push((key, val));
        }
        Ok(())
    }

    fn finish(self) -> HostValue {
        let object = HostValue::Object(self.entries);
        match self.variant {
            Some(variant) => HostValue::Object(vec![(HostString::from(variant), object)]),
            None => object,
        }
    }
}

impl SerializeMap for ObjectSer<'_> {
    type Ok = HostValue;
    type Error = Error;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Error> {
        let key = match key.serialize(HostSerializer(&mut *self.budget))? {
            HostValue::String(s) => s,
            HostValue::Bool(b) => HostString::from(if b { "true" } else { "false" }),
            HostValue::Number(n) if n.is_finite() && n.fract() == 0.0 => HostString::from(format!("{n:.0}")),
            _ => return Err(Error::Message("map key must be a string".to_owned())),
        };
        self.key = Some(key);
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        let key = self.key.take().ok_or_else(|| Error::Message("map value without key".to_owned()))?;
        self.insert(key, value)
    }

    fn end(self) -> Result<HostValue, Error> {
        Ok(self.finish())
    }
}

impl SerializeStruct for ObjectSer<'_> {
    type Ok = HostValue;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, value: &T) -> Result<(), Error> {
        self.insert(HostString::from(key), value)
    }

    fn end(self) -> Result<HostValue, Error> {
        Ok(self.finish())
    }
}

impl SerializeStructVariant for ObjectSer<'_> {
    type Ok = HostValue;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, value: &T) -> Result<(), Error> {
        self.insert(HostString::from(key), value)
    }

    fn end(self) -> Result<HostValue, Error> {
        Ok(self.finish())
    }
}

// --- Deserializer ---

struct Budget {
    left: usize,
    limit: usize,
    bytes: u64,
    max_bytes: u64,
    max_depth: usize,
}

impl Budget {
    fn new(limit: usize, max_bytes: u64, max_depth: usize) -> Self {
        Self { left: limit, limit, bytes: 0, max_bytes, max_depth }
    }

    fn charge(&mut self) -> Result<(), Error> {
        let Some(rest) = self.left.checked_sub(1) else {
            return Err(Error::Limit(format!("the plugin's value is refused: it has more than {} parts", self.limit)));
        };
        self.left = rest;
        Ok(())
    }

    fn charge_bytes(&mut self, bytes: usize) -> Result<(), Error> {
        self.bytes = self.bytes.saturating_add(bytes as u64);
        if self.bytes > self.max_bytes {
            return Err(Error::Limit(format!(
                "the plugin's value is refused: its text is more than {} bytes",
                self.max_bytes
            )));
        }
        Ok(())
    }

    fn charge_host_str(&mut self, s: &HostString) -> Result<(), Error> {
        match s.as_str() {
            Some(s) => self.charge_bytes(s.len()),
            None => self.charge_bytes(s.to_string_lossy().len()),
        }
    }

    fn check_room(&self, needed: usize) -> Result<(), Error> {
        if needed > self.left {
            return Err(Error::Limit(format!("the plugin's value is refused: it has more than {} parts", self.limit)));
        }
        Ok(())
    }

    fn enter(&self, depth: usize) -> Result<usize, Error> {
        let next = depth + 1;
        if next > self.max_depth {
            return Err(Error::Limit(format!(
                "the plugin's value is refused: nested deeper than {} levels",
                self.max_depth
            )));
        }
        Ok(next)
    }
}

/// Charges every node of `value` without allocating, for ignored/skipped fields.
fn charge_tree(value: &HostValue, budget: &mut Budget, depth: usize) -> Result<(), Error> {
    budget.charge()?;
    match value {
        HostValue::String(s) => budget.charge_host_str(s)?,
        HostValue::Bytes(b) => budget.charge_bytes(b.len())?,
        HostValue::Array(items) => {
            let next = budget.enter(depth)?;
            budget.check_room(items.len())?;
            for item in items {
                match item {
                    Some(v) => charge_tree(v, budget, next)?,
                    None => budget.charge()?,
                }
            }
        }
        HostValue::Object(fields) => {
            let next = budget.enter(depth)?;
            budget.check_room(fields.len())?;
            for (k, v) in fields {
                budget.charge()?;
                budget.charge_host_str(k)?;
                charge_tree(v, budget, next)?;
            }
        }
        _ => {}
    }
    Ok(())
}

struct HostDeserializer<'de, 'b> {
    value: &'de HostValue,
    budget: &'b mut Budget,
    depth: usize,
}

impl<'de> HostDeserializer<'de, '_> {
    fn visit_str<V: Visitor<'de>>(s: &'de HostString, budget: &mut Budget, visitor: V) -> Result<V::Value, Error> {
        match s.as_str() {
            Some(s) => {
                budget.charge_bytes(s.len())?;
                visitor.visit_borrowed_str(s)
            }
            None => {
                let owned = s.to_string_lossy().into_owned();
                budget.charge_bytes(owned.len())?;
                visitor.visit_string(owned)
            }
        }
    }
}

impl<'de> Deserializer<'de> for HostDeserializer<'de, '_> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.budget.charge()?;
        match self.value {
            HostValue::Undefined | HostValue::Null => visitor.visit_unit(),
            HostValue::Bool(b) => visitor.visit_bool(*b),
            HostValue::Number(n) => {
                let n = *n;
                if n.is_finite() && n.fract() == 0.0 {
                    if (0.0..=MAX_SAFE_INT).contains(&n) {
                        return visitor.visit_u64(n as u64);
                    }
                    if (-MAX_SAFE_INT..0.0).contains(&n) {
                        return visitor.visit_i64(n as i64);
                    }
                }
                if n.is_finite() { visitor.visit_f64(n) } else { visitor.visit_unit() }
            }
            HostValue::String(s) => Self::visit_str(s, self.budget, visitor),
            HostValue::Bytes(b) => {
                self.budget.charge_bytes(b.len())?;
                visitor.visit_borrowed_bytes(b)
            }
            HostValue::Array(items) => {
                let next = self.budget.enter(self.depth)?;
                self.budget.check_room(items.len())?;
                visitor.visit_seq(HostSeq { items: items.iter(), budget: self.budget, depth: next })
            }
            HostValue::Object(fields) => {
                let next = self.budget.enter(self.depth)?;
                self.budget.check_room(fields.len())?;
                visitor.visit_map(HostMap { fields: fields.iter(), pending: None, budget: self.budget, depth: next })
            }
            other => Err(unexpected(other, "a value")),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.value {
            HostValue::Undefined | HostValue::Null => {
                self.budget.charge()?;
                visitor.visit_none()
            }
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _: &'static str, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.budget.charge()?;
        match self.value {
            HostValue::String(s) => match s.as_str() {
                Some(s) => {
                    self.budget.charge_bytes(s.len())?;
                    visitor.visit_enum(s.into_deserializer())
                }
                None => {
                    let owned = s.to_string_lossy().into_owned();
                    self.budget.charge_bytes(owned.len())?;
                    visitor.visit_enum(owned.into_deserializer())
                }
            },
            HostValue::Object(fields) => {
                let next = self.budget.enter(self.depth)?;
                self.budget.check_room(fields.len())?;
                let mut found = None;
                for (key, val) in fields {
                    if matches!(val, HostValue::Undefined) {
                        self.budget.charge()?;
                        self.budget.charge_host_str(key)?;
                        continue;
                    }
                    if found.is_some() {
                        return Err(Error::Message("expected a single-key enum object".to_owned()));
                    }
                    found = Some((key, val));
                }
                let Some((key, value)) = found else {
                    return Err(Error::Message("expected a tagged enum object, got empty object".to_owned()));
                };
                visitor.visit_enum(MapEnum { key, value, budget: self.budget, depth: next })
            }
            other => Err(unexpected(other, "a string or enum object")),
        }
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.budget.charge()?;
        match self.value {
            HostValue::Number(n) => visitor.visit_f32(*n as f32),
            other => Err(unexpected(other, "a number")),
        }
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.budget.charge()?;
        match self.value {
            HostValue::Number(n) => visitor.visit_f64(*n),
            other => Err(unexpected(other, "a number")),
        }
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        charge_tree(self.value, self.budget, self.depth)?;
        visitor.visit_unit()
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct map struct identifier
    }
}

struct HostSeq<'de, 'b> {
    items: std::slice::Iter<'de, Option<HostValue>>,
    budget: &'b mut Budget,
    depth: usize,
}

impl<'de> SeqAccess<'de> for HostSeq<'de, '_> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Error> {
        static HOLE: HostValue = HostValue::Undefined;
        let Some(item) = self.items.next() else { return Ok(None) };
        let value = item.as_ref().unwrap_or(&HOLE);
        seed.deserialize(HostDeserializer { value, budget: self.budget, depth: self.depth }).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.items.len())
    }
}

struct HostMap<'de, 'b> {
    fields: std::slice::Iter<'de, (HostString, HostValue)>,
    pending: Option<&'de HostValue>,
    budget: &'b mut Budget,
    depth: usize,
}

impl<'de> MapAccess<'de> for HostMap<'de, '_> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Error> {
        for (key, value) in self.fields.by_ref() {
            if matches!(value, HostValue::Undefined) {
                self.budget.charge()?;
                self.budget.charge_host_str(key)?;
                continue;
            }
            self.pending = Some(value);
            return seed.deserialize(KeyDeserializer { key, budget: self.budget }).map(Some);
        }
        Ok(None)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        let value = self.pending.take().ok_or_else(|| Error::Message("map value without key".to_owned()))?;
        seed.deserialize(HostDeserializer { value, budget: self.budget, depth: self.depth })
    }
}

struct KeyDeserializer<'de, 'b> {
    key: &'de HostString,
    budget: &'b mut Budget,
}

impl<'de> Deserializer<'de> for KeyDeserializer<'de, '_> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.budget.charge()?;
        HostDeserializer::visit_str(self.key, self.budget, visitor)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

struct MapEnum<'de, 'b> {
    key: &'de HostString,
    value: &'de HostValue,
    budget: &'b mut Budget,
    depth: usize,
}

impl<'de, 'b> EnumAccess<'de> for MapEnum<'de, 'b> {
    type Error = Error;
    type Variant = HostDeserializer<'de, 'b>;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self::Variant), Error> {
        let key = seed.deserialize(KeyDeserializer { key: self.key, budget: self.budget })?;
        Ok((key, HostDeserializer { value: self.value, budget: self.budget, depth: self.depth }))
    }
}

impl<'de> VariantAccess<'de> for HostDeserializer<'de, '_> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        self.budget.charge()?;
        match self.value {
            HostValue::Undefined | HostValue::Null => Ok(()),
            other => Err(unexpected(other, "null or undefined")),
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        seed.deserialize(self)
    }

    fn tuple_variant<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_seq(visitor)
    }

    fn struct_variant<V: Visitor<'de>>(self, _: &'static [&'static str], visitor: V) -> Result<V::Value, Error> {
        self.deserialize_map(visitor)
    }
}

fn unexpected(value: &HostValue, expected: &str) -> Error {
    // What crosses from script ([`copy`]) is plain data.
    let kind = match value {
        HostValue::Undefined => "undefined",
        HostValue::Null => "null",
        HostValue::Bool(_) => "a boolean",
        HostValue::Number(_) => "a number",
        HostValue::String(_) => "a string",
        HostValue::Array(_) => "an array",
        HostValue::Object(_) => "an object",
        HostValue::Bytes(_) => "bytes",
        _ => "a host value",
    };
    Error::Message(format!("invalid type: {kind}, expected {expected}"))
}
