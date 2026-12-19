//! Non-generic `serde_json::Value` builders shared across first-run migration so cold seed
//! modules do not expand `serde_json::json!` (`Map::new` + `Map::insert` + `to_value().unwrap()`)
//! at every call site. Every helper preserves key insertion order (`serde_json/preserve_order`)
//! and `null` for `None` to match `json!`.

use serde_json::{Map, Value};

/// Builds a `Value::Object` from `(key, value)` pairs in order, pre-sizing once and taking each
/// value out of the caller's stack slice without cloning or heap-allocating a staging buffer.
#[inline(never)]
pub(super) fn obj(pairs: &mut [(&str, Value)]) -> Value {
    let mut out = Map::with_capacity(pairs.len());
    for (k, v) in pairs {
        out.insert((*k).to_owned(), v.take());
    }
    Value::Object(out)
}

/// Builds a single-entry `Value::Object`.
#[inline(never)]
pub(super) fn pair(key: &str, value: Value) -> Value {
    obj(&mut [(key, value)])
}

/// Builds a `Value::Object` from borrowed string pairs in order (zero caller drop glue).
#[inline(never)]
pub(super) fn str_obj(pairs: &[(&str, &str)]) -> Value {
    let mut out = Map::with_capacity(pairs.len());
    for &(k, v) in pairs {
        out.insert(k.to_owned(), Value::String(v.to_owned()));
    }
    Value::Object(out)
}

/// Builds a `Value::Array` from strings without invoking `serde_json::to_value`.
#[inline(never)]
pub(super) fn str_array(items: &[String]) -> Value {
    Value::Array(items.iter().cloned().map(Value::String).collect())
}
