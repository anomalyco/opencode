//! Serde visitors for borrowed SSE event envelopes and their fields.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

use super::{BorrowedDelta, BorrowedEvent, BorrowedLocation, BorrowedStepStreamed, BorrowedToolProgress, DeltaKind};

/// JSON string deserialized as `Cow::Borrowed` when unescaped (zero allocation) and `Cow::Owned`
/// when escape sequences are present; rejects `null` and non-string JSON values.
struct BorrowedStr<'de>(Cow<'de, str>);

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
struct IdField;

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

/// Top-level `"created"` validator (`packages/schema/src/event.ts`: finite JSON number or string).
struct CreatedField;

impl<'de> Deserialize<'de> for CreatedField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CreatedVisitor;
        impl<'de> Visitor<'de> for CreatedVisitor {
            type Value = CreatedField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a finite timestamp number or string")
            }

            fn visit_u64<E: de::Error>(self, _v: u64) -> Result<Self::Value, E> {
                Ok(CreatedField)
            }

            fn visit_i64<E: de::Error>(self, _v: i64) -> Result<Self::Value, E> {
                Ok(CreatedField)
            }

            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                if v.is_finite() {
                    Ok(CreatedField)
                } else {
                    Err(de::Error::custom("non-finite created timestamp"))
                }
            }

            fn visit_str<E: de::Error>(self, _v: &str) -> Result<Self::Value, E> {
                Ok(CreatedField)
            }
        }
        deserializer.deserialize_any(CreatedVisitor)
    }
}

/// Top-level `"durable"` validator (`packages/schema/src/event.ts`: `DurableEnvelope`
/// `{aggregateID, seq, version}`, or `bool` / `null`).
struct DurableField;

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
struct LocationField<'de>(Option<BorrowedLocation<'de>>);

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
                    Some(directory) => Ok(LocationField(Some(BorrowedLocation { directory, workspace_id }))),
                    None => Err(de::Error::custom("empty location object")),
                }
            }
        }
        deserializer.deserialize_any(LocationVisitor)
    }
}

/// Standard `"data"` object for `session.text.delta`, `session.reasoning.delta`,
/// `session.step.streamed`, `session.tool.progress`, and empty `server.heartbeat`. Rejects any
/// unknown, duplicated, or wrong-typed field.
struct BorrowedData<'de> {
    session_id: Option<Cow<'de, str>>,
    assistant_message_id: Option<Cow<'de, str>>,
    ordinal: Option<u64>,
    part_id: Option<Cow<'de, str>>,
    delta: Option<Cow<'de, str>>,
    id: Option<Cow<'de, str>>,
    metadata: Option<&'de RawValue>,
}

impl BorrowedData<'_> {
    fn is_empty(&self) -> bool {
        self.session_id.is_none()
            && self.assistant_message_id.is_none()
            && self.ordinal.is_none()
            && self.part_id.is_none()
            && self.delta.is_none()
            && self.id.is_none()
            && self.metadata.is_none()
    }
}

impl<'de> Deserialize<'de> for BorrowedData<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DataVisitor;
        impl<'de> Visitor<'de> for DataVisitor {
            type Value = BorrowedData<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a standard delta, step-streamed, or tool-progress data object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut session_id = None;
                let mut assistant_message_id = None;
                let mut ordinal = None;
                let mut part_id = None;
                let mut delta = None;
                let mut id = None;
                let mut metadata = None;
                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "sessionID" if session_id.is_none() => {
                            session_id = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "assistantMessageID" if assistant_message_id.is_none() => {
                            assistant_message_id = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "ordinal" if ordinal.is_none() => {
                            ordinal = Some(map.next_value::<u64>()?);
                        }
                        "partID" if part_id.is_none() => {
                            part_id = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "delta" if delta.is_none() => {
                            delta = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "id" if id.is_none() => {
                            id = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "metadata" if metadata.is_none() => {
                            metadata = Some(map.next_value::<&'de RawValue>()?);
                        }
                        _ => return Err(de::Error::custom("non-standard data field")),
                    }
                }
                Ok(BorrowedData { session_id, assistant_message_id, ordinal, part_id, delta, id, metadata })
            }
        }
        deserializer.deserialize_map(DataVisitor)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FastKind {
    Heartbeat,
    TextDelta,
    ReasoningDelta,
    StepStreamed,
    ToolProgress,
}

impl<'de> Deserialize<'de> for BorrowedEvent<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EnvelopeVisitor;
        impl<'de> Visitor<'de> for EnvelopeVisitor {
            type Value = BorrowedEvent<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an SSE event envelope object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut kind: Option<FastKind> = None;
                let mut data: Option<BorrowedData<'de>> = None;
                let mut location: Option<BorrowedLocation<'de>> = None;
                let mut seen_data = false;
                let mut seen_location = false;
                let mut seen_id = false;
                let mut seen_created = false;
                let mut seen_durable = false;

                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "type" if kind.is_none() => {
                            let BorrowedStr(ty) = map.next_value::<BorrowedStr<'de>>()?;
                            kind = Some(match ty.as_ref() {
                                "session.text.delta" => FastKind::TextDelta,
                                "session.reasoning.delta" => FastKind::ReasoningDelta,
                                "session.step.streamed" => FastKind::StepStreamed,
                                "session.tool.progress" => FastKind::ToolProgress,
                                "server.heartbeat" => FastKind::Heartbeat,
                                _ => return Err(de::Error::custom("non-fast event type")),
                            });
                        }
                        "data" if !seen_data => {
                            seen_data = true;
                            data = Some(map.next_value::<BorrowedData<'de>>()?);
                        }
                        "location" if !seen_location => {
                            seen_location = true;
                            location = map.next_value::<LocationField<'de>>()?.0;
                        }
                        "id" if !seen_id => {
                            seen_id = true;
                            map.next_value::<IdField>()?;
                        }
                        "created" if !seen_created => {
                            seen_created = true;
                            map.next_value::<CreatedField>()?;
                        }
                        "durable" if !seen_durable => {
                            seen_durable = true;
                            map.next_value::<DurableField>()?;
                        }
                        _ => return Err(de::Error::custom("non-standard or duplicate envelope field")),
                    }
                }

                match kind {
                    Some(FastKind::Heartbeat) => {
                        if data.is_none_or(|d| d.is_empty()) {
                            Ok(BorrowedEvent::Ignore)
                        } else {
                            Err(de::Error::custom("non-empty heartbeat data"))
                        }
                    }
                    Some(k @ (FastKind::TextDelta | FastKind::ReasoningDelta)) => {
                        let Some(d) = data else {
                            return Err(de::Error::custom("missing data"));
                        };
                        if d.id.is_some() || d.metadata.is_some() {
                            return Err(de::Error::custom("unexpected field on delta"));
                        }
                        let (Some(session_id), Some(assistant_message_id), Some(delta)) =
                            (d.session_id, d.assistant_message_id, d.delta)
                        else {
                            return Err(de::Error::custom("missing required delta field"));
                        };
                        let delta_kind = if k == FastKind::TextDelta { DeltaKind::Text } else { DeltaKind::Reasoning };
                        Ok(BorrowedEvent::Delta(BorrowedDelta {
                            kind: delta_kind,
                            location,
                            session_id,
                            assistant_message_id,
                            ordinal: d.ordinal,
                            part_id: d.part_id,
                            delta,
                        }))
                    }
                    Some(FastKind::StepStreamed) => {
                        let Some(d) = data else {
                            return Err(de::Error::custom("missing data"));
                        };
                        if d.ordinal.is_some() || d.part_id.is_some() || d.delta.is_some() || d.id.is_some() || d.metadata.is_some() {
                            return Err(de::Error::custom("unexpected field on step.streamed"));
                        }
                        let (Some(session_id), Some(assistant_message_id)) = (d.session_id, d.assistant_message_id) else {
                            return Err(de::Error::custom("missing required step.streamed field"));
                        };
                        Ok(BorrowedEvent::StepStreamed(BorrowedStepStreamed {
                            location,
                            session_id,
                            assistant_message_id,
                        }))
                    }
                    Some(FastKind::ToolProgress) => {
                        let Some(d) = data else {
                            return Err(de::Error::custom("missing data"));
                        };
                        if d.ordinal.is_some() || d.part_id.is_some() || d.delta.is_some() {
                            return Err(de::Error::custom("unexpected field on tool.progress"));
                        }
                        let (Some(session_id), Some(assistant_message_id), Some(id), Some(metadata)) =
                            (d.session_id, d.assistant_message_id, d.id, d.metadata)
                        else {
                            return Err(de::Error::custom("missing required tool.progress field"));
                        };
                        let raw_metadata = metadata.get();
                        if !raw_metadata.trim_start().starts_with('{') || has_out_of_range_number(raw_metadata) {
                            return Err(de::Error::custom("non-object or out-of-range tool.progress metadata"));
                        }
                        Ok(BorrowedEvent::ToolProgress(BorrowedToolProgress {
                            location,
                            session_id,
                            assistant_message_id,
                            id,
                            raw_metadata,
                        }))
                    }
                    None => Err(de::Error::custom("missing type")),
                }
            }
        }
        deserializer.deserialize_map(EnvelopeVisitor)
    }
}

/// Verifies that a syntax-validated `&RawValue` slice contains no JSON number that overflows
/// `serde_json::Number` (`f64::MAX`), preserving exact `WireError` parity with `Value` parsing
/// while skipping normal <=308-byte non-exponent numbers and quoted strings in a single pass.
fn has_out_of_range_number(raw: &str) -> bool {
    let b = raw.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() {
                    let Some(off) = b[i..].iter().position(|&c| c == b'"' || c == b'\\') else {
                        return false;
                    };
                    i += off;
                    if b[i] == b'"' {
                        i += 1;
                        break;
                    }
                    i = (i + 2).min(b.len());
                }
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                let mut has_exp = false;
                i += 1;
                while i < b.len() {
                    match b[i] {
                        b'0'..=b'9' | b'.' | b'+' | b'-' => i += 1,
                        b'e' | b'E' => {
                            has_exp = true;
                            i += 1;
                        }
                        _ => break,
                    }
                }
                if (has_exp || i - start > 308)
                    && serde_json::from_str::<serde_json::Number>(&raw[start..i]).is_err()
                {
                    return true;
                }
            }
            _ => i += 1,
        }
    }
    false
}
