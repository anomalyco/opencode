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

impl<'de> Deserialize<'de> for BorrowedData<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DataVisitor;
        impl<'de> Visitor<'de> for DataVisitor {
            type Value = BorrowedData<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a standard streaming SSE data object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut session_id = None;
                let mut assistant_message_id = None;
                let mut ordinal = None;
                let mut part_id = None;
                let mut delta = None;
                let mut text = None;
                let mut native = None;
                let mut cost = None;
                let mut tokens = None;
                let mut id = None;
                let mut name = None;
                let mut input = None;
                let mut metadata = None;
                let mut content = None;
                let mut error = None;
                let mut executed = None;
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
                        "text" if text.is_none() => {
                            text = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "native" if native.is_none() => {
                            native = Some(map.next_value::<&'de RawValue>()?);
                        }
                        "cost" if cost.is_none() => {
                            cost = Some(map.next_value::<UsageCost>()?.0);
                        }
                        "tokens" if tokens.is_none() => {
                            tokens = Some(map.next_value::<UsageTokens>()?.0);
                        }
                        "id" if id.is_none() => {
                            id = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "name" if name.is_none() => {
                            name = Some(map.next_value::<BorrowedStr<'de>>()?.0);
                        }
                        "input" if input.is_none() => {
                            input = Some(map.next_value::<&'de RawValue>()?);
                        }
                        "metadata" if metadata.is_none() => {
                            metadata = Some(map.next_value::<&'de RawValue>()?);
                        }
                        "content" if content.is_none() => {
                            content = Some(map.next_value::<&'de RawValue>()?);
                        }
                        "error" if error.is_none() => {
                            error = Some(map.next_value::<&'de RawValue>()?);
                        }
                        "executed" if executed.is_none() => {
                            executed = Some(map.next_value::<bool>()?);
                        }
                        _ => return Err(de::Error::custom("non-standard data field")),
                    }
                }
                Ok(BorrowedData {
                    session_id,
                    assistant_message_id,
                    ordinal,
                    part_id,
                    delta,
                    text,
                    native,
                    cost,
                    tokens,
                    id,
                    name,
                    input,
                    metadata,
                    content,
                    error,
                    executed,
                })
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
                let mut raw_data: Option<&'de RawValue> = None;
                let mut location: Option<BorrowedLocation<'de>> = None;
                let mut seen_data = false;
                let mut seen_location = false;
                let mut seen_id = false;
                let mut created = None;
                let mut seen_durable = false;

                while let Some(BorrowedStr(key)) = map.next_key::<BorrowedStr<'de>>()? {
                    match key.as_ref() {
                        "type" if kind.is_none() => {
                            let BorrowedStr(ty) = map.next_value::<BorrowedStr<'de>>()?;
                            kind = Some(match ty.as_ref() {
                                "session.text.delta" => FastKind::TextDelta,
                                "session.reasoning.delta" => FastKind::ReasoningDelta,
                                "session.text.started" => FastKind::TextStarted,
                                "session.text.ended" => FastKind::TextEnded,
                                "session.reasoning.started" => FastKind::ReasoningStarted,
                                "session.reasoning.ended" => FastKind::ReasoningEnded,
                                "session.usage.updated" => FastKind::UsageUpdated,
                                "session.step.streamed" => FastKind::StepStreamed,
                                "session.tool.input.started" => FastKind::ToolInputStarted,
                                "session.tool.progress" => FastKind::ToolProgress,
                                "session.tool.called" => FastKind::ToolCalled,
                                "session.tool.success" => FastKind::ToolSuccess,
                                "session.tool.failed" => FastKind::ToolFailed,
                                "server.heartbeat" => FastKind::Heartbeat,
                                _ => return Err(de::Error::custom("non-fast event type")),
                            });
                        }
                        "data" if !seen_data => {
                            seen_data = true;
                            raw_data = Some(map.next_value::<&'de RawValue>()?);
                        }
                        "location" if !seen_location => {
                            seen_location = true;
                            location = map.next_value::<LocationField<'de>>()?.0;
                        }
                        "id" if !seen_id => {
                            seen_id = true;
                            map.next_value::<IdField>()?;
                        }
                        "created" if created.is_none() => {
                            created = Some(map.next_value::<CreatedField>()?);
                        }
                        "durable" if !seen_durable => {
                            seen_durable = true;
                            map.next_value::<DurableField>()?;
                        }
                        _ => return Err(de::Error::custom("non-standard or duplicate envelope field")),
                    }
                }

                let raw_data_str = raw_data.map(RawValue::get);
                let data = match (kind, raw_data_str) {
                    (None, _) => return Err(de::Error::custom("missing type")),
                    (_, Some(raw)) => Some(
                        serde_json::from_str::<BorrowedData<'de>>(raw).map_err(de::Error::custom)?,
                    ),
                    (_, None) => None,
                };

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
                        if d.id.is_some()
                            || d.metadata.is_some()
                            || d.has_tool_lifecycle_fields()
                            || d.has_part_body_fields()
                            || d.has_usage_fields()
                        {
                            return Err(de::Error::custom("unexpected field on delta"));
                        }
                        let (Some(session_id), Some(assistant_message_id), Some(delta)) =
                            (d.session_id, d.assistant_message_id, d.delta)
                        else {
                            return Err(de::Error::custom("missing required delta field"));
                        };
                        let delta_kind = if k == FastKind::TextDelta {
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
                    Some(
                        k @ (FastKind::TextStarted
                        | FastKind::TextEnded
                        | FastKind::ReasoningStarted
                        | FastKind::ReasoningEnded),
                    ) => {
                        let Some(d) = data else {
                            return Err(de::Error::custom("missing data"));
                        };
                        if d.delta.is_some()
                            || d.id.is_some()
                            || d.metadata.is_some()
                            || d.has_tool_lifecycle_fields()
                            || d.has_usage_fields()
                        {
                            return Err(de::Error::custom("unexpected field on part lifecycle"));
                        }
                        let is_started = matches!(k, FastKind::TextStarted | FastKind::ReasoningStarted);
                        if is_started && d.text.is_some() {
                            return Err(de::Error::custom("unexpected text field on part started"));
                        }
                        let (Some(session_id), Some(assistant_message_id)) =
                            (d.session_id, d.assistant_message_id)
                        else {
                            return Err(de::Error::custom("missing required part lifecycle field"));
                        };
                        let raw_native = d.native.map(RawValue::get);
                        if raw_native.is_some_and(has_out_of_range_number) {
                            return Err(de::Error::custom("out-of-range number in part native"));
                        }
                        let lifecycle_kind = match k {
                            FastKind::TextStarted => PartLifecycleKind::TextStarted,
                            FastKind::TextEnded => PartLifecycleKind::TextEnded,
                            FastKind::ReasoningStarted => PartLifecycleKind::ReasoningStarted,
                            FastKind::ReasoningEnded => PartLifecycleKind::ReasoningEnded,
                            _ => unreachable!(),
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
                    Some(FastKind::UsageUpdated) => {
                        let Some(d) = data else {
                            return Err(de::Error::custom("missing data"));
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
                            return Err(de::Error::custom("unexpected field on usage.updated"));
                        }
                        let Some(session_id) = d.session_id else {
                            return Err(de::Error::custom("missing required usage.updated field"));
                        };
                        Ok(BorrowedEvent::UsageUpdated(BorrowedUsageUpdated {
                            location,
                            session_id,
                            cost: d.cost,
                            tokens: d.tokens,
                        }))
                    }
                    Some(FastKind::StepStreamed) => {
                        let Some(d) = data else {
                            return Err(de::Error::custom("missing data"));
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
                            return Err(de::Error::custom("unexpected field on step.streamed"));
                        }
                        let (Some(session_id), Some(assistant_message_id)) =
                            (d.session_id, d.assistant_message_id)
                        else {
                            return Err(de::Error::custom("missing required step.streamed field"));
                        };
                        Ok(BorrowedEvent::StepStreamed(BorrowedStepStreamed {
                            event_created: created.and_then(|c| c.0),
                            location,
                            session_id,
                            assistant_message_id,
                        }))
                    }
                    Some(FastKind::ToolProgress) => {
                        let Some(d) = data else {
                            return Err(de::Error::custom("missing data"));
                        };
                        if d.ordinal.is_some()
                            || d.part_id.is_some()
                            || d.delta.is_some()
                            || d.has_tool_lifecycle_fields()
                            || d.has_part_body_fields()
                            || d.has_usage_fields()
                        {
                            return Err(de::Error::custom("unexpected field on tool.progress"));
                        }
                        let (Some(session_id), Some(assistant_message_id), Some(id), Some(metadata)) =
                            (d.session_id, d.assistant_message_id, d.id, d.metadata)
                        else {
                            return Err(de::Error::custom("missing required tool.progress field"));
                        };
                        let raw_metadata = metadata.get();
                        if !raw_metadata.trim_start().starts_with('{')
                            || has_out_of_range_number(raw_metadata)
                        {
                            return Err(de::Error::custom(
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
                    Some(
                        k @ (FastKind::ToolInputStarted
                        | FastKind::ToolCalled
                        | FastKind::ToolSuccess
                        | FastKind::ToolFailed),
                    ) => {
                        let Some(d) = data else {
                            return Err(de::Error::custom("missing data"));
                        };
                        if d.ordinal.is_some()
                            || d.part_id.is_some()
                            || d.delta.is_some()
                            || d.has_part_body_fields()
                            || d.has_usage_fields()
                        {
                            return Err(de::Error::custom("unexpected field on tool event"));
                        }
                        if matches!(k, FastKind::ToolInputStarted | FastKind::ToolCalled)
                            && (d.metadata.is_some() || d.content.is_some() || d.error.is_some())
                        {
                            return Err(de::Error::custom("unexpected finish field on tool start"));
                        }
                        if k == FastKind::ToolInputStarted && d.executed.is_some() {
                            return Err(de::Error::custom(
                                "unexpected executed field on tool.input.started",
                            ));
                        }
                        let (Some(session_id), Some(assistant_message_id), Some(id)) =
                            (d.session_id, d.assistant_message_id, d.id)
                        else {
                            return Err(de::Error::custom("missing required tool event field"));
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
                            return Err(de::Error::custom("out-of-range number in tool event"));
                        }
                        let tool_kind = match k {
                            FastKind::ToolInputStarted => ToolEventKind::InputStarted,
                            FastKind::ToolCalled => ToolEventKind::Called,
                            FastKind::ToolSuccess => ToolEventKind::Success,
                            FastKind::ToolFailed => ToolEventKind::Failed,
                            _ => unreachable!(),
                        };
                        let Some(raw_data) = raw_data_str else {
                            return Err(de::Error::custom("missing data"));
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
