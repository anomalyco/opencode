//! JSON helpers shared by the types and, later, the protocol encoders.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Number, Value};

/// The largest integer JavaScript represents exactly (`Number.MAX_SAFE_INTEGER + 1`).
const SAFE_INTEGER: f64 = 9_007_199_254_740_992.0;

/// `value` as JavaScript's `JSON.stringify` writes it: an integral float prints as an integer (`0`, not `0.0`), and
/// `NaN` or an infinity becomes `null`.
pub fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < SAFE_INTEGER {
        return Value::Number(Number::from(value as i64));
    }
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// `serialize_with` for an optional float field written with [`js_number`].
pub(crate) fn optional_js_number<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => js_number(*value).serialize(serializer),
        None => serializer.serialize_none(),
    }
}

/// `deserialize_with` for an optional field whose `null` is a value, not an absent field: `Option<Value>` keeps
/// `Some(Value::Null)` and `Option<Option<T>>` keeps `Some(None)`. Pair it with `#[serde(default)]`.
pub(crate) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn writes_numbers_like_javascript() {
        assert_eq!(serde_json::to_string(&js_number(0.0)).unwrap(), "0");
        assert_eq!(serde_json::to_string(&js_number(-0.0)).unwrap(), "0");
        assert_eq!(serde_json::to_string(&js_number(1.0)).unwrap(), "1");
        assert_eq!(serde_json::to_string(&js_number(0.9)).unwrap(), "0.9");
        assert_eq!(serde_json::to_string(&js_number(-0.5)).unwrap(), "-0.5");
        assert_eq!(js_number(f64::NAN), json!(null));
        assert_eq!(js_number(f64::INFINITY), json!(null));
    }
}
