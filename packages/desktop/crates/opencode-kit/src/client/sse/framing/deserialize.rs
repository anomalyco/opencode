//! Serde visitors for borrowed SSE event envelopes and their `data` payloads.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

use super::fields::{
    BorrowedStr, CreatedField, DurableField, IdField, LocationField, UsageCost, UsageTokens,
};
use super::{
    BorrowedDelta, BorrowedEvent, BorrowedLocation, BorrowedPartLifecycle, BorrowedStepStreamed,
    BorrowedToolEvent, BorrowedToolProgress, BorrowedUsageUpdated, DeltaKind, PartLifecycleKind,
    ToolEventKind,
};
use crate::model::Tokens;

/// Standard `"data"` object for hot zero-DOM SSE events (`delta`, `part lifecycle`, `usage`,
/// `step.streamed`, `tool.{input.started,called,progress,success,failed}`, and empty
/// `server.heartbeat`). Rejects any unknown, duplicated, or wrong-typed field.
#[derive(Default)]
struct BorrowedData<'de> {
    session_id: Option<Cow<'de, str>>,
    assistant_message_id: Option<Cow<'de, str>>,
    ordinal: Option<u64>,
    part_id: Option<Cow<'de, str>>,
    delta: Option<Cow<'de, str>>,
    text: Option<Cow<'de, str>>,
    native: Option<&'de RawValue>,
    cost: Option<serde_json::Number>,
    tokens: Option<Tokens>,
    id: Option<Cow<'de, str>>,
    name: Option<Cow<'de, str>>,
    input: Option<&'de RawValue>,
    metadata: Option<&'de RawValue>,
    content: Option<&'de RawValue>,
    error: Option<&'de RawValue>,
    executed: Option<bool>,
}

impl BorrowedData<'_> {
    fn is_empty(&self) -> bool {
        self.session_id.is_none()
            && self.assistant_message_id.is_none()
            && self.ordinal.is_none()
            && self.part_id.is_none()
            && self.delta.is_none()
            && self.text.is_none()
            && self.native.is_none()
            && self.cost.is_none()
            && self.tokens.is_none()
            && self.id.is_none()
            && self.name.is_none()
            && self.input.is_none()
            && self.metadata.is_none()
            && self.content.is_none()
            && self.error.is_none()
            && self.executed.is_none()
    }

    fn has_tool_lifecycle_fields(&self) -> bool {
        self.name.is_some()
            || self.input.is_some()
            || self.content.is_some()
            || self.error.is_some()
            || self.executed.is_some()
    }

    fn has_usage_fields(&self) -> bool {
        self.cost.is_some() || self.tokens.is_some()
    }

    fn has_part_body_fields(&self) -> bool {
        self.text.is_some() || self.native.is_some()
    }
}

#[derive(Clone, Copy)]
enum DataStrField {
    SessionId,
    AssistantMessageId,
    PartId,
    Delta,
    Text,
    Id,
    Name,
}

#[derive(Clone, Copy)]
enum DataRawField {
    Native,
    Input,
    Metadata,
    Content,
    Error,
}

#[derive(Clone, Copy)]
enum DataField {
    Str(DataStrField),
    Raw(DataRawField),
    Ordinal,
    Cost,
    Tokens,
    Executed,
}

#[inline(never)]
fn parse_data_field(key: &str) -> Option<DataField> {
    match key {
        "sessionID" => Some(DataField::Str(DataStrField::SessionId)),
        "assistantMessageID" => Some(DataField::Str(DataStrField::AssistantMessageId)),
        "ordinal" => Some(DataField::Ordinal),
        "partID" => Some(DataField::Str(DataStrField::PartId)),
        "delta" => Some(DataField::Str(DataStrField::Delta)),
        "text" => Some(DataField::Str(DataStrField::Text)),
        "native" => Some(DataField::Raw(DataRawField::Native)),
        "cost" => Some(DataField::Cost),
        "tokens" => Some(DataField::Tokens),
        "id" => Some(DataField::Str(DataStrField::Id)),
        "name" => Some(DataField::Str(DataStrField::Name)),
        "input" => Some(DataField::Raw(DataRawField::Input)),
        "metadata" => Some(DataField::Raw(DataRawField::Metadata)),
        "content" => Some(DataField::Raw(DataRawField::Content)),
        "error" => Some(DataField::Raw(DataRawField::Error)),
        "executed" => Some(DataField::Executed),
        _ => None,
    }
}

impl<'de> BorrowedData<'de> {
    #[inline(never)]
    fn str_slot(&mut self, field: DataStrField) -> &mut Option<Cow<'de, str>> {
        match field {
            DataStrField::SessionId => &mut self.session_id,
            DataStrField::AssistantMessageId => &mut self.assistant_message_id,
            DataStrField::PartId => &mut self.part_id,
            DataStrField::Delta => &mut self.delta,
            DataStrField::Text => &mut self.text,
            DataStrField::Id => &mut self.id,
            DataStrField::Name => &mut self.name,
        }
    }

    #[inline(never)]
    fn raw_slot(&mut self, field: DataRawField) -> &mut Option<&'de RawValue> {
        match field {
            DataRawField::Native => &mut self.native,
            DataRawField::Input => &mut self.input,
            DataRawField::Metadata => &mut self.metadata,
            DataRawField::Content => &mut self.content,
            DataRawField::Error => &mut self.error,
        }
    }
}

#[cold]
fn non_standard_data_field<E: de::Error>() -> E {
    de::Error::custom("non-standard data field")
}

impl<'de> Deserialize<'de> for BorrowedData<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DataVisitor;
        impl<'de> Visitor<'de> for DataVisitor {
            type Value = BorrowedData<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a standard streaming SSE data object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut data = BorrowedData::default();
                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    let Some(field) = parse_data_field(&key) else {
                        return Err(non_standard_data_field());
                    };
                    match field {
                        DataField::Str(f) => {
                            let slot = data.str_slot(f);
                            if slot.is_some() {
                                return Err(non_standard_data_field());
                            }
                            *slot = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        DataField::Raw(f) => {
                            let slot = data.raw_slot(f);
                            if slot.is_some() {
                                return Err(non_standard_data_field());
                            }
                            *slot = Some(map.next_value::<&'de RawValue>()?);
                        }
                        DataField::Ordinal if data.ordinal.is_none() => {
                            data.ordinal = Some(map.next_value::<u64>()?);
                        }
                        DataField::Cost if data.cost.is_none() => {
                            data.cost = Some(map.next_value::<UsageCost>()?.0);
                        }
                        DataField::Tokens if data.tokens.is_none() => {
                            data.tokens = Some(map.next_value::<UsageTokens>()?.0);
                        }
                        DataField::Executed if data.executed.is_none() => {
                            data.executed = Some(map.next_value::<bool>()?);
                        }
                        _ => return Err(non_standard_data_field()),
                    }
                }
                Ok(data)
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
    TextStarted,
    TextEnded,
    ReasoningStarted,
    ReasoningEnded,
    UsageUpdated,
    StepStreamed,
    ToolInputStarted,
    ToolProgress,
    ToolCalled,
    ToolSuccess,
    ToolFailed,
}

#[derive(Default)]
struct EnvelopeFields<'de> {
    kind: Option<FastKind>,
    raw_data: Option<&'de RawValue>,
    location: Option<BorrowedLocation<'de>>,
    created: Option<CreatedField>,
}

enum EnvelopeError {
    Static(&'static str),
    Json(serde_json::Error),
}

#[cold]
fn map_envelope_error<E: de::Error>(err: EnvelopeError) -> E {
    match err {
        EnvelopeError::Static(msg) => de::Error::custom(msg),
        EnvelopeError::Json(err) => de::Error::custom(err),
    }
}

#[inline(never)]
fn parse_fast_kind(ty: &str) -> Option<FastKind> {
    match ty {
        "session.text.delta" => Some(FastKind::TextDelta),
        "session.reasoning.delta" => Some(FastKind::ReasoningDelta),
        "session.text.started" => Some(FastKind::TextStarted),
        "session.text.ended" => Some(FastKind::TextEnded),
        "session.reasoning.started" => Some(FastKind::ReasoningStarted),
        "session.reasoning.ended" => Some(FastKind::ReasoningEnded),
        "session.usage.updated" => Some(FastKind::UsageUpdated),
        "session.step.streamed" => Some(FastKind::StepStreamed),
        "session.tool.input.started" => Some(FastKind::ToolInputStarted),
        "session.tool.progress" => Some(FastKind::ToolProgress),
        "session.tool.called" => Some(FastKind::ToolCalled),
        "session.tool.success" => Some(FastKind::ToolSuccess),
        "session.tool.failed" => Some(FastKind::ToolFailed),
        "server.heartbeat" => Some(FastKind::Heartbeat),
        _ => None,
    }
}

#[inline(never)]
fn finish_envelope(fields: EnvelopeFields<'_>) -> Result<BorrowedEvent<'_>, EnvelopeError> {
    let Some(kind) = fields.kind else {
        return Err(EnvelopeError::Static("missing type"));
    };
    let raw_data_str = fields.raw_data.map(RawValue::get);
    let data = match raw_data_str {
        Some(raw) => Some(serde_json::from_str::<BorrowedData<'_>>(raw).map_err(EnvelopeError::Json)?),
        None => None,
    };
    let location = fields.location;
    match kind {
        FastKind::Heartbeat => {
            if data.is_none_or(|d| d.is_empty()) {
                Ok(BorrowedEvent::Ignore)
            } else {
                Err(EnvelopeError::Static("non-empty heartbeat data"))
            }
        }
        FastKind::TextDelta | FastKind::ReasoningDelta => {
            let Some(d) = data else {
                return Err(EnvelopeError::Static("missing data"));
            };
            if d.id.is_some()
                || d.metadata.is_some()
                || d.has_tool_lifecycle_fields()
                || d.has_part_body_fields()
                || d.has_usage_fields()
            {
                return Err(EnvelopeError::Static("unexpected field on delta"));
            }
            let (Some(session_id), Some(assistant_message_id), Some(delta)) =
                (d.session_id, d.assistant_message_id, d.delta)
            else {
                return Err(EnvelopeError::Static("missing required delta field"));
            };
            let delta_kind = if kind == FastKind::TextDelta {
                DeltaKind::Text
            } else {
                DeltaKind::Reasoning
            };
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
        FastKind::TextStarted
        | FastKind::TextEnded
        | FastKind::ReasoningStarted
        | FastKind::ReasoningEnded => {
            let Some(d) = data else {
                return Err(EnvelopeError::Static("missing data"));
            };
            if d.delta.is_some()
                || d.id.is_some()
                || d.metadata.is_some()
                || d.has_tool_lifecycle_fields()
                || d.has_usage_fields()
            {
                return Err(EnvelopeError::Static("unexpected field on part lifecycle"));
            }
            let is_started = matches!(kind, FastKind::TextStarted | FastKind::ReasoningStarted);
            if is_started && d.text.is_some() {
                return Err(EnvelopeError::Static("unexpected text field on part started"));
            }
            let (Some(session_id), Some(assistant_message_id)) =
                (d.session_id, d.assistant_message_id)
            else {
                return Err(EnvelopeError::Static("missing required part lifecycle field"));
            };
            let raw_native = d.native.map(RawValue::get);
            if raw_native.is_some_and(has_out_of_range_number) {
                return Err(EnvelopeError::Static("out-of-range number in part native"));
            }
            let lifecycle_kind = match kind {
                FastKind::TextStarted => PartLifecycleKind::TextStarted,
                FastKind::TextEnded => PartLifecycleKind::TextEnded,
                FastKind::ReasoningStarted => PartLifecycleKind::ReasoningStarted,
                _ => PartLifecycleKind::ReasoningEnded,
            };
            Ok(BorrowedEvent::PartLifecycle(BorrowedPartLifecycle {
                kind: lifecycle_kind,
                location,
                session_id,
                assistant_message_id,
                ordinal: d.ordinal,
                part_id: d.part_id,
                text: d.text,
                raw_native,
            }))
        }
        FastKind::UsageUpdated => {
            let Some(d) = data else {
                return Err(EnvelopeError::Static("missing data"));
            };
            if d.assistant_message_id.is_some()
                || d.ordinal.is_some()
                || d.part_id.is_some()
                || d.delta.is_some()
                || d.id.is_some()
                || d.metadata.is_some()
                || d.has_tool_lifecycle_fields()
                || d.has_part_body_fields()
            {
                return Err(EnvelopeError::Static("unexpected field on usage.updated"));
            }
            let Some(session_id) = d.session_id else {
                return Err(EnvelopeError::Static("missing required usage.updated field"));
            };
            Ok(BorrowedEvent::UsageUpdated(BorrowedUsageUpdated {
                location,
                session_id,
                cost: d.cost,
                tokens: d.tokens,
            }))
        }
        FastKind::StepStreamed => {
            let Some(d) = data else {
                return Err(EnvelopeError::Static("missing data"));
            };
            if d.ordinal.is_some()
                || d.part_id.is_some()
                || d.delta.is_some()
                || d.id.is_some()
                || d.metadata.is_some()
                || d.has_tool_lifecycle_fields()
                || d.has_part_body_fields()
                || d.has_usage_fields()
            {
                return Err(EnvelopeError::Static("unexpected field on step.streamed"));
            }
            let (Some(session_id), Some(assistant_message_id)) =
                (d.session_id, d.assistant_message_id)
            else {
                return Err(EnvelopeError::Static("missing required step.streamed field"));
            };
            Ok(BorrowedEvent::StepStreamed(BorrowedStepStreamed {
                event_created: fields.created.and_then(|c| c.0),
                location,
                session_id,
                assistant_message_id,
            }))
        }
        FastKind::ToolProgress => {
            let Some(d) = data else {
                return Err(EnvelopeError::Static("missing data"));
            };
            if d.ordinal.is_some()
                || d.part_id.is_some()
                || d.delta.is_some()
                || d.has_tool_lifecycle_fields()
                || d.has_part_body_fields()
                || d.has_usage_fields()
            {
                return Err(EnvelopeError::Static("unexpected field on tool.progress"));
            }
            let (Some(session_id), Some(assistant_message_id), Some(id), Some(metadata)) =
                (d.session_id, d.assistant_message_id, d.id, d.metadata)
            else {
                return Err(EnvelopeError::Static("missing required tool.progress field"));
            };
            let raw_metadata = metadata.get();
            if !raw_metadata.trim_start().starts_with('{') || has_out_of_range_number(raw_metadata) {
                return Err(EnvelopeError::Static(
                    "non-object or out-of-range tool.progress metadata",
                ));
            }
            Ok(BorrowedEvent::ToolProgress(BorrowedToolProgress {
                location,
                session_id,
                assistant_message_id,
                id,
                raw_metadata,
            }))
        }
        FastKind::ToolInputStarted
        | FastKind::ToolCalled
        | FastKind::ToolSuccess
        | FastKind::ToolFailed => {
            let Some(d) = data else {
                return Err(EnvelopeError::Static("missing data"));
            };
            if d.ordinal.is_some()
                || d.part_id.is_some()
                || d.delta.is_some()
                || d.has_part_body_fields()
                || d.has_usage_fields()
            {
                return Err(EnvelopeError::Static("unexpected field on tool event"));
            }
            if matches!(kind, FastKind::ToolInputStarted | FastKind::ToolCalled)
                && (d.metadata.is_some() || d.content.is_some() || d.error.is_some())
            {
                return Err(EnvelopeError::Static("unexpected finish field on tool start"));
            }
            if kind == FastKind::ToolInputStarted && d.executed.is_some() {
                return Err(EnvelopeError::Static(
                    "unexpected executed field on tool.input.started",
                ));
            }
            let (Some(session_id), Some(assistant_message_id), Some(id)) =
                (d.session_id, d.assistant_message_id, d.id)
            else {
                return Err(EnvelopeError::Static("missing required tool event field"));
            };
            let raw_input = d.input.map(RawValue::get);
            let raw_metadata = d.metadata.map(RawValue::get);
            let raw_content = d.content.map(RawValue::get);
            let raw_error = d.error.map(RawValue::get);
            if [raw_input, raw_metadata, raw_content, raw_error]
                .into_iter()
                .flatten()
                .any(has_out_of_range_number)
            {
                return Err(EnvelopeError::Static("out-of-range number in tool event"));
            }
            let tool_kind = match kind {
                FastKind::ToolInputStarted => ToolEventKind::InputStarted,
                FastKind::ToolCalled => ToolEventKind::Called,
                FastKind::ToolSuccess => ToolEventKind::Success,
                _ => ToolEventKind::Failed,
            };
            let Some(raw_data) = raw_data_str else {
                return Err(EnvelopeError::Static("missing data"));
            };
            Ok(BorrowedEvent::ToolEvent(BorrowedToolEvent {
                kind: tool_kind,
                location,
                session_id,
                assistant_message_id,
                id,
                name: d.name,
                raw_data,
                raw_input,
                raw_metadata,
                raw_content,
                raw_error,
            }))
        }
    }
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
                let mut fields = EnvelopeFields::default();
                let mut seen_data = false;
                let mut seen_location = false;
                let mut seen_id = false;
                let mut seen_durable = false;

                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "type" if fields.kind.is_none() => {
                            let BorrowedStr(ty) = map.next_value::<BorrowedStr<'de>>()?;
                            fields.kind = Some(
                                parse_fast_kind(&ty)
                                    .ok_or_else(|| de::Error::custom("non-fast event type"))?,
                            );
                        }
                        "data" if !seen_data => {
                            seen_data = true;
                            fields.raw_data = Some(map.next_value::<&'de RawValue>()?);
                        }
                        "location" if !seen_location => {
                            seen_location = true;
                            fields.location = map.next_value::<LocationField<'de>>()?.0;
                        }
                        "id" if !seen_id => {
                            seen_id = true;
                            map.next_value::<IdField>()?;
                        }
                        "created" if fields.created.is_none() => {
                            fields.created = Some(map.next_value::<CreatedField>()?);
                        }
                        "durable" if !seen_durable => {
                            seen_durable = true;
                            map.next_value::<DurableField>()?;
                        }
                        _ => return Err(de::Error::custom("non-standard or duplicate envelope field")),
                    }
                }
                finish_envelope(fields).map_err(map_envelope_error)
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
