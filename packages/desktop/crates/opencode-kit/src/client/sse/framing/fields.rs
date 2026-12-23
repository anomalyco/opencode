//! Strict zero-DOM Serde visitors for borrowed SSE envelope fields and `session.usage.updated`
//! numeric fields (`cost`, `tokens`).

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, Visitor};

use super::BorrowedLocation;
use crate::model::Tokens;

/// JSON string deserialized as `Cow::Borrowed` when unescaped (zero allocation) and `Cow::Owned`
/// when escape sequences are present; rejects `null` and non-string JSON values.
pub(super) struct BorrowedStr<'de>(pub(super) Cow<'de, str>);

impl<'de> Deserialize<'de> for BorrowedStr<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StrVisitor;
        impl<'de> Visitor<'de> for StrVisitor {
            type Value = BorrowedStr<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string")
            }

            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Borrowed(v)))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Owned(v.to_owned())))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Owned(v)))
            }
        }
        deserializer.deserialize_str(StrVisitor)
    }
}

/// Top-level `"id"` validator (`packages/schema/src/event.ts`: `Event.ID` string, or `u64`).
/// Rejects arbitrary nested or out-of-range JSON so `parse_payload_value` enforces exact errors.
pub(super) struct IdField;

impl<'de> Deserialize<'de> for IdField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct IdVisitor;
        impl<'de> Visitor<'de> for IdVisitor {
            type Value = IdField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an event id string or unsigned integer")
            }

            fn visit_str<E: de::Error>(self, _v: &str) -> Result<Self::Value, E> {
                Ok(IdField)
            }

            fn visit_u64<E: de::Error>(self, _v: u64) -> Result<Self::Value, E> {
                Ok(IdField)
            }
        }
        deserializer.deserialize_any(IdVisitor)
    }
}

/// Server time in milliseconds. Keep accepting legacy string envelope fields.
pub(super) struct CreatedField(pub(super) Option<i64>);

impl<'de> Deserialize<'de> for CreatedField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CreatedVisitor;
        impl<'de> Visitor<'de> for CreatedVisitor {
            type Value = CreatedField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a finite timestamp number or string")
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(CreatedField(i64::try_from(v).ok()))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(CreatedField(Some(v)))
            }

            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                if v.is_finite() {
                    Ok(CreatedField(Some(v as i64)))
                } else {
                    Err(de::Error::custom("non-finite created timestamp"))
                }
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(CreatedField(v.parse().ok()))
            }
        }
        deserializer.deserialize_any(CreatedVisitor)
    }
}

/// Top-level `"durable"` validator (`packages/schema/src/event.ts`: `DurableEnvelope`
/// `{aggregateID, seq, version}`, or `bool` / `null`).
pub(super) struct DurableField;

impl<'de> Deserialize<'de> for DurableField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DurableVisitor;
        impl<'de> Visitor<'de> for DurableVisitor {
            type Value = DurableField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("null, a boolean, or a {aggregateID, seq, version} object")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(DurableField)
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(DurableField)
            }

            fn visit_bool<E: de::Error>(self, _v: bool) -> Result<Self::Value, E> {
                Ok(DurableField)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut seen_aggregate = false;
                let mut seen_seq = false;
                let mut seen_version = false;
                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "aggregateID" if !seen_aggregate => {
                            seen_aggregate = true;
                            map.next_value::<BorrowedStr<'de>>()?;
                        }
                        "seq" if !seen_seq => {
                            seen_seq = true;
                            map.next_value::<u64>()?;
                        }
                        "version" if !seen_version => {
                            seen_version = true;
                            map.next_value::<u64>()?;
                        }
                        _ => return Err(de::Error::custom("non-standard durable field")),
                    }
                }
                if seen_aggregate && seen_seq && seen_version {
                    Ok(DurableField)
                } else {
                    Err(de::Error::custom("incomplete durable object"))
                }
            }
        }
        deserializer.deserialize_any(DurableVisitor)
    }
}

/// Top-level `"location"` field (`packages/schema/src/location.ts:9-12`,
/// `packages/core/src/bus.ts:515-519`): either `null` (`None`) or
/// `{"directory": "<str>", "workspaceID"?: "<str>"}` (`Some`). Any extra key, empty object, or
/// non-string/non-object value fails so the caller falls back losslessly to `Value`.
pub(super) struct LocationField<'de>(pub(super) Option<BorrowedLocation<'de>>);

impl<'de> Deserialize<'de> for LocationField<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LocationVisitor;
        impl<'de> Visitor<'de> for LocationVisitor {
            type Value = LocationField<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("null or a {directory, workspaceID?} object")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LocationField(None))
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LocationField(None))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut dir: Option<Cow<'de, str>> = None;
                let mut workspace_id: Option<Cow<'de, str>> = None;
                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "directory" if dir.is_none() => {
                            dir = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "workspaceID" if workspace_id.is_none() => {
                            workspace_id = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        _ => return Err(de::Error::custom("non-standard location field")),
                    }
                }
                match dir {
                    Some(directory) => {
                        Ok(LocationField(Some(BorrowedLocation { directory, workspace_id })))
                    }
                    None => Err(de::Error::custom("empty location object")),
                }
            }
        }
        deserializer.deserialize_any(LocationVisitor)
    }
}

/// Finite JSON number preserved as `serde_json::Number` so `StreamUsageUpdated::to_value`
/// reproduces exact integer/float wire formatting with zero heap allocation.
pub(super) struct UsageCost(pub(super) serde_json::Number);

impl<'de> Deserialize<'de> for UsageCost {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = UsageCost;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a finite cost number")
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(UsageCost(serde_json::Number::from(v)))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(UsageCost(serde_json::Number::from(v)))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(v)
                    .map(UsageCost)
                    .ok_or_else(|| de::Error::custom("non-finite cost"))
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct UsageTokenCache {
    read: u64,
    write: u64,
}

impl<'de> Deserialize<'de> for UsageTokenCache {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = UsageTokenCache;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a {read, write} token cache object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut read = None;
                let mut write = None;
                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "read" if read.is_none() => read = Some(map.next_value::<u64>()?),
                        "write" if write.is_none() => write = Some(map.next_value::<u64>()?),
                        _ => return Err(de::Error::custom("non-standard token cache field")),
                    }
                }
                match (read, write) {
                    (Some(read), Some(write)) => Ok(UsageTokenCache { read, write }),
                    _ => Err(de::Error::custom("incomplete token cache object")),
                }
            }
        }
        deserializer.deserialize_map(V)
    }
}

/// Strict `TokenUsage.Info` (`packages/schema/src/token-usage.ts`) visitor accepting standard
/// non-negative integer counts and falling back to `Value` on any non-standard shape.
pub(super) struct UsageTokens(pub(super) Tokens);

impl<'de> Deserialize<'de> for UsageTokens {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = UsageTokens;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a {input, output, reasoning, cache} token usage object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut input = None;
                let mut output = None;
                let mut reasoning = None;
                let mut cache = None;
                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "input" if input.is_none() => input = Some(map.next_value::<u64>()?),
                        "output" if output.is_none() => output = Some(map.next_value::<u64>()?),
                        "reasoning" if reasoning.is_none() => {
                            reasoning = Some(map.next_value::<u64>()?)
                        }
                        "cache" if cache.is_none() => {
                            cache = Some(map.next_value::<UsageTokenCache>()?)
                        }
                        _ => return Err(de::Error::custom("non-standard token usage field")),
                    }
                }
                match (input, output, reasoning, cache) {
                    (Some(input), Some(output), Some(reasoning), Some(c)) => Ok(UsageTokens(Tokens {
                        input,
                        output,
                        cache_read: c.read,
                        cache_write: c.write,
                        reasoning,
                    })),
                    _ => Err(de::Error::custom("incomplete token usage object")),
                }
            }
        }
        deserializer.deserialize_map(V)
    }
}
