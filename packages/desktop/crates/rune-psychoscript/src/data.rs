//! [`Data`]: plain, `Send` owned values that cross VM boundaries: worker threads into scripts,
//! host signals ([`Script::fire`](crate::Script::fire)), and hot-reload state.

use std::collections::BTreeMap;

use crate::bridge::{HostCtx, Val};

/// A plain, owned value without functions or live VM references. `Send`, so worker threads can return one.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Data {
    #[default]
    Nil,
    Bool(bool),
    /// A whole number within IEEE 754 safe integer range.
    Integer(i64),
    Number(f64),
    String(String),
    /// Raw bytes (`Uint8Array` / `ArrayBuffer`).
    Bytes(Vec<u8>),
    /// A JS array (0-based).
    List(Vec<Data>),
    /// A JS plain object with string keys.
    Map(BTreeMap<String, Data>),
}

/// Deepest nesting [`Data`] converts before stopping at `Nil`.
const MAX_DEPTH: usize = 64;

/// Maximum values visited in one [`Data`] conversion so cyclic/DAG graphs stay bounded.
pub(crate) const MAX_VALUES: usize = 65_536;

impl Data {
    /// Creates a [`Data::Bytes`] payload.
    pub fn bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Data::Bytes(bytes.into())
    }

    /// The value as a boolean, if it is one.
    pub fn as_bool(&self) -> Option<bool> {
        if let Data::Bool(b) = self {
            Some(*b)
        } else {
            None
        }
    }

    /// The value as a number, if it is one.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Data::Number(n) => Some(*n),
            Data::Integer(i) => Some(*i as f64),
            _ => None,
        }
    }

    /// The value as an integer, if it is a whole number.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Data::Integer(i) => Some(*i),
            _ => None,
        }
    }

    /// The value as a string, if it is one.
    pub fn as_str(&self) -> Option<&str> {
        if let Data::String(s) = self {
            Some(s)
        } else {
            None
        }
    }

    /// The value as raw bytes, if it is [`Data::Bytes`].
    pub fn as_bytes(&self) -> Option<&[u8]> {
        if let Data::Bytes(b) = self {
            Some(b)
        } else {
            None
        }
    }

    /// The field `key` of a map, or [`Data::Nil`].
    pub fn get(&self, key: &str) -> &Data {
        const NIL: Data = Data::Nil;
        match self {
            Data::Map(m) => m.get(key).unwrap_or(&NIL),
            _ => &NIL,
        }
    }

    /// Converts a live JS [`Val`] to owned [`Data`] within the default depth and visit budgets.
    pub fn from_val(ctx: &HostCtx<'_>, val: Val) -> Data {
        let mut budget = MAX_VALUES;
        Self::from_val_budget(ctx, val, &mut budget)
    }

    /// Converts a live JS [`Val`] to owned [`Data`], sharing `budget` across multiple conversions.
    pub fn from_val_budget(ctx: &HostCtx<'_>, val: Val, budget: &mut usize) -> Data {
        from_val_inner(ctx, val, 0, budget)
    }

    /// Materializes this [`Data`] inside the live VM.
    pub fn to_val(&self, ctx: &mut HostCtx<'_>) -> Val {
        to_val_inner(self, ctx, 0)
    }

    /// Decodes into a host record via serde.
    #[cfg(feature = "serde")]
    pub fn decode<T: serde::de::DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_value(self.to_json())
    }

    /// Converts to [`serde_json::Value`].
    #[cfg(feature = "serde")]
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::Value as J;
        match self {
            Data::Nil => J::Null,
            Data::Bool(b) => J::Bool(*b),
            Data::Integer(i) => J::from(*i),
            Data::Number(n) => serde_json::Number::from_f64(*n).map_or(J::Null, J::Number),
            Data::String(s) => J::String(s.clone()),
            Data::Bytes(b) => J::Array(b.iter().map(|&x| J::from(x)).collect()),
            Data::List(items) => J::Array(items.iter().map(Data::to_json).collect()),
            Data::Map(fields) => {
                J::Object(fields.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())
            }
        }
    }

    /// Converts a [`serde_json::Value`] into [`Data`].
    #[cfg(feature = "serde")]
    pub fn from_json(v: &serde_json::Value) -> Data {
        use serde_json::Value as J;
        match v {
            J::Null => Data::Nil,
            J::Bool(b) => Data::Bool(*b),
            J::Number(n) => n
                .as_i64()
                .map_or_else(|| Data::Number(n.as_f64().unwrap_or(0.0)), Data::Integer),
            J::String(s) => Data::String(s.clone()),
            J::Array(items) => Data::List(items.iter().map(Data::from_json).collect()),
            J::Object(fields) => {
                Data::Map(fields.iter().map(|(k, v)| (k.clone(), Data::from_json(v))).collect())
            }
        }
    }
}

fn from_val_inner(ctx: &HostCtx<'_>, v: Val, depth: usize, budget: &mut usize) -> Data {
    if *budget == 0 {
        return Data::Nil;
    }
    *budget -= 1;
    if v.is_nullish() {
        return Data::Nil;
    }
    if let Some(b) = v.as_bool() {
        return Data::Bool(b);
    }
    if let Some(i) = v.as_i64() {
        return Data::Integer(i);
    }
    if let Some(n) = v.as_f64() {
        return Data::Number(n);
    }
    if let Some(s) = ctx.to_string_lossy(v) {
        return Data::String(s);
    }
    if let Some(bytes) = ctx.as_bytes(v) {
        return Data::Bytes(bytes.to_vec());
    }
    if depth >= MAX_DEPTH {
        return Data::Nil;
    }
    if let Some(len) = ctx.array_len(v) {
        let mut items = Vec::with_capacity(len.min(*budget));
        for i in 0..len {
            if *budget == 0 {
                break;
            }
            let elem = ctx.array_get(v, i).unwrap_or(Val::UNDEFINED);
            items.push(from_val_inner(ctx, elem, depth + 1, budget));
        }
        return Data::List(items);
    }
    if ctx.is_object(v) {
        let mut fields = BTreeMap::new();
        ctx.obj_for_each(v, |k, val| {
            if *budget == 0 || val.is_undefined() || ctx.is_fn(val) {
                return;
            }
            fields.insert(k.to_owned(), from_val_inner(ctx, val, depth + 1, budget));
        });
        return Data::Map(fields);
    }
    Data::Nil
}

fn to_val_inner(data: &Data, ctx: &mut HostCtx<'_>, depth: usize) -> Val {
    match data {
        Data::Nil => Val::NULL,
        Data::Bool(b) => Val::bool(*b),
        Data::Integer(i) => Val::from(*i),
        Data::Number(n) => Val::num(*n),
        Data::String(s) => ctx.new_str(s),
        Data::Bytes(b) => ctx.new_bytes(b),
        Data::List(_) | Data::Map(_) if depth >= MAX_DEPTH => Val::NULL,
        Data::List(items) => {
            let arr = ctx.new_array(items.len());
            for item in items {
                let v = to_val_inner(item, ctx, depth + 1);
                ctx.array_push(arr, v);
            }
            arr
        }
        Data::Map(fields) => {
            let obj = ctx.new_object(fields.len());
            for (k, v) in fields {
                let val = to_val_inner(v, ctx, depth + 1);
                ctx.obj_set_str(obj, k, val);
            }
            obj
        }
    }
}

impl From<bool> for Data {
    fn from(v: bool) -> Self {
        Data::Bool(v)
    }
}

impl From<f64> for Data {
    fn from(v: f64) -> Self {
        Data::Number(v)
    }
}

impl From<i64> for Data {
    fn from(v: i64) -> Self {
        Data::Integer(v)
    }
}

impl From<&str> for Data {
    fn from(v: &str) -> Self {
        Data::String(v.to_owned())
    }
}

impl From<String> for Data {
    fn from(v: String) -> Self {
        Data::String(v)
    }
}

impl<T: Into<Data>> From<Vec<T>> for Data {
    fn from(v: Vec<T>) -> Self {
        Data::List(v.into_iter().map(Into::into).collect())
    }
}
