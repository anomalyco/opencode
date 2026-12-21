//! Streaming tool-argument accumulator shared across wire protocols.
#![cfg_attr(not(test), allow(dead_code))]
//!
//! Port of `packages/ai/src/protocols/utils/tool-stream.ts`.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::error::{AiError, Result};
use crate::partial_json::{allow, parse_partial_json};
use crate::schema::events::{
    StreamEvent, ToolCallEvent, ToolInputDeltaEvent, ToolInputEndEvent, ToolInputErrorEvent,
    ToolInputStartEvent,
};
use crate::schema::options::NativeMetadata;

/// One pending streamed tool call accumulating raw JSON argument text.
/// Incoming delta passed to [`ToolStreamState::append_or_start`].
#[derive(Debug, Clone, Default)]
pub struct ToolStreamDelta<'a> {
    pub id: Option<&'a str>,
    pub name: Option<&'a str>,
    pub text: &'a str,
    pub native: Option<NativeMetadata>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingTool {
    pub id: String,
    pub name: String,
    pub namespace: Option<String>,
    pub input: String,
    pub provider_executed: Option<bool>,
    pub native: Option<NativeMetadata>,
}

/// Sparse parser state keyed by the provider's stream-local tool key (`usize` index or `String` item_id).
#[derive(Debug, Clone, Default)]
pub struct ToolStreamState<K: Ord> {
    pub tools: BTreeMap<K, PendingTool>,
}

impl<K: Ord> ToolStreamState<K> {
    pub fn empty() -> Self {
        Self {
            tools: BTreeMap::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Register a tool call whose start event arrived before any argument deltas.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn start(&mut self, key: K, tool: PendingTool) {
        self.tools.insert(key, tool);
    }

    /// Append argument text to a tool, starting it if `key` is not open yet.
    pub fn append_or_start(
        &mut self,
        route: &str,
        key: K,
        delta: ToolStreamDelta<'_>,
        missing_tool_message: &str,
    ) -> Result<Vec<StreamEvent>> {
        if let Some(existing) = self.tools.get_mut(&key) {
            if delta.text.is_empty() {
                return Ok(Vec::new());
            }
            existing.input.push_str(delta.text);
            if existing.native.is_none() && delta.native.is_some() {
                existing.native = delta.native;
            }
            return Ok(vec![input_delta(existing, delta.text)]);
        }

        let resolved_id = delta.id.filter(|s| !s.is_empty());
        let resolved_name = delta.name.filter(|s| !s.is_empty());
        let (Some(resolved_id), Some(resolved_name)) = (resolved_id, resolved_name) else {
            return Err(AiError::invalid_output(route, missing_tool_message, None));
        };

        let tool = PendingTool {
            id: resolved_id.to_owned(),
            name: resolved_name.to_owned(),
            namespace: None,
            input: delta.text.to_owned(),
            provider_executed: None,
            native: delta.native,
        };
        let mut events = vec![input_start(&tool)];
        if !delta.text.is_empty() {
            events.push(input_delta(&tool, delta.text));
        }
        self.tools.insert(key, tool);
        Ok(events)
    }

    /// Append argument text to an already started tool; returns `None` when `key` is not open.
    pub fn append(&mut self, key: &K, text: &str) -> Option<Vec<StreamEvent>> {
        let tool = self.tools.get_mut(key)?;
        if text.is_empty() {
            return Some(Vec::new());
        }
        tool.input.push_str(text);
        Some(vec![input_delta(tool, text)])
    }

    /// Append argument text to a tool that must already have been started.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn append_existing(
        &mut self,
        route: &str,
        key: &K,
        text: &str,
        missing_tool_message: &str,
    ) -> Result<Vec<StreamEvent>> {
        self.append(key, text)
            .ok_or_else(|| AiError::invalid_output(route, missing_tool_message, None))
    }

    /// Finalize one pending tool call, parsing its raw JSON strictly.
    ///
    /// Malformed local tool arguments become [`StreamEvent::ToolInputError`] so the loop can ask
    /// the model to retry; malformed provider-executed tool arguments fail the stream.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn finish(
        &mut self,
        route: &str,
        key: &K,
        input_override: Option<&str>,
    ) -> Result<Vec<StreamEvent>> {
        let Some(tool) = self.tools.remove(key) else {
            return Ok(Vec::new());
        };
        finalize_tool(route, tool, input_override)
    }

    /// Finalize every pending tool call in key order and clear state.
    pub fn finish_all(&mut self, route: &str) -> Result<Vec<StreamEvent>> {
        let pending = std::mem::take(&mut self.tools);
        let mut out = Vec::with_capacity(pending.len() * 2);
        for (_, tool) in pending {
            out.extend(finalize_tool(route, tool, None)?);
        }
        Ok(out)
    }
}

fn input_start(tool: &PendingTool) -> StreamEvent {
    StreamEvent::ToolInputStart(ToolInputStartEvent {
        id: tool.id.clone(),
        name: tool.name.clone(),
        namespace: tool.namespace.clone(),
        provider_executed: tool.provider_executed.filter(|&v| v),
        native: tool.native.clone(),
    })
}

fn input_delta(tool: &PendingTool, text: &str) -> StreamEvent {
    let parsed =
        parse_partial_json(&tool.input, allow::ALL).unwrap_or_else(|_| Value::Object(Map::new()));
    StreamEvent::ToolInputDelta(ToolInputDeltaEvent {
        id: tool.id.clone(),
        name: tool.name.clone(),
        namespace: tool.namespace.clone(),
        text: text.to_owned(),
        input: Some(parsed),
    })
}

fn finalize_tool(
    route: &str,
    tool: PendingTool,
    input_override: Option<&str>,
) -> Result<Vec<StreamEvent>> {
    let raw = input_override.unwrap_or(&tool.input);
    let parse_src = if raw.is_empty() { "{}" } else { raw };
    let call_event = match serde_json::from_str::<Value>(parse_src) {
        Ok(input) => StreamEvent::ToolCall(ToolCallEvent {
            id: tool.id.clone(),
            name: tool.name.clone(),
            namespace: tool.namespace.clone(),
            input,
            provider_executed: tool.provider_executed.filter(|&v| v),
            native: tool.native.clone(),
        }),
        Err(err) => {
            if tool.provider_executed == Some(true) {
                return Err(AiError::invalid_output(
                    route,
                    format!(
                        "Malformed JSON arguments for provider-executed tool `{}`: {err}",
                        tool.name
                    ),
                    Some(raw.to_owned()),
                ));
            }
            StreamEvent::ToolInputError(ToolInputErrorEvent {
                id: tool.id.clone(),
                name: tool.name.clone(),
                namespace: tool.namespace.clone(),
                raw: raw.to_owned(),
            })
        }
    };

    Ok(vec![
        StreamEvent::ToolInputEnd(ToolInputEndEvent {
            id: tool.id,
            name: tool.name,
            namespace: tool.namespace,
            native: tool.native,
        }),
        call_event,
    ])
}
