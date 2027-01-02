//! Zero-DOM typed SSE event payloads carried on [`super::Incoming`] with lazy lossless JSON
//! materialization (`to_value` / `materialize_full_data`) for subscribing plugins and fixtures.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::Value;

use crate::model;

/// Wire `eventLocation` payload (`packages/schema/src/location.ts:9-12`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventLocation {
    pub directory: String,
    pub workspace_id: Option<String>,
}

impl EventLocation {
    pub fn heap_bytes(&self) -> usize {
        self.directory
            .capacity()
            .saturating_add(self.workspace_id.as_ref().map_or(0, String::capacity))
    }

    fn to_value(&self) -> Value {
        let mut loc = serde_json::Map::with_capacity(1 + usize::from(self.workspace_id.is_some()));
        loc.insert("directory".to_owned(), Value::String(self.directory.clone()));
        if let Some(ws) = &self.workspace_id {
            loc.insert("workspaceID".to_owned(), Value::String(ws.clone()));
        }
        Value::Object(loc)
    }
}

/// Hot SSE delta stream kind decoded without a `serde_json::Value` DOM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeltaKind {
    Text,
    Reasoning,
}

impl DeltaKind {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "session.text.delta",
            Self::Reasoning => "session.reasoning.delta",
        }
    }

    #[inline]
    pub const fn is_text(self) -> bool {
        matches!(self, Self::Text)
    }
}

/// Zero-DOM `session.text.delta` / `session.reasoning.delta` SSE frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamDelta {
    pub kind: DeltaKind,
    pub session_id: String,
    pub assistant_message_id: String,
    pub ordinal: Option<u64>,
    pub part_id: Option<String>,
    pub delta: String,
    pub location: Option<EventLocation>,
    pub hub_at_us: Option<u64>,
}

impl StreamDelta {
    #[inline]
    pub const fn event_type(&self) -> &'static str {
        self.kind.as_str()
    }

    /// Materializes the exact wire JSON `data` object lazily for subscribing plugins or fixtures.
    pub fn to_value(&self) -> Value {
        let cap = 3
            + usize::from(self.ordinal.is_some())
            + usize::from(self.part_id.is_some())
            + usize::from(self.location.is_some())
            + usize::from(self.hub_at_us.is_some());
        let mut map = serde_json::Map::with_capacity(cap);
        map.insert("sessionID".to_owned(), Value::String(self.session_id.clone()));
        map.insert(
            "assistantMessageID".to_owned(),
            Value::String(self.assistant_message_id.clone()),
        );
        if let Some(ord) = self.ordinal {
            map.insert("ordinal".to_owned(), Value::Number(ord.into()));
        }
        if let Some(pid) = &self.part_id {
            map.insert("partID".to_owned(), Value::String(pid.clone()));
        }
        map.insert("delta".to_owned(), Value::String(self.delta.clone()));
        if let Some(loc) = &self.location {
            map.insert("eventLocation".to_owned(), loc.to_value());
        }
        if let Some(hub_at) = self.hub_at_us {
            map.insert(super::super::hub::HUB_AT.to_owned(), hub_at.into());
        }
        Value::Object(map)
    }

    pub fn heap_bytes(&self) -> usize {
        self.session_id
            .capacity()
            .saturating_add(self.assistant_message_id.capacity())
            .saturating_add(self.part_id.as_ref().map_or(0, String::capacity))
            .saturating_add(self.delta.capacity())
            .saturating_add(self.location.as_ref().map_or(0, EventLocation::heap_bytes))
    }
}

/// Zero-DOM `session.step.streamed` SSE frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamStep {
    pub event_created: Option<i64>,
    pub session_id: String,
    pub assistant_message_id: String,
    pub location: Option<EventLocation>,
    pub hub_at_us: Option<u64>,
}

impl StreamStep {
    #[inline]
    pub const fn event_type(&self) -> &'static str {
        "session.step.streamed"
    }

    /// Materializes the exact wire JSON `data` object lazily for subscribing plugins or fixtures.
    pub fn to_value(&self) -> Value {
        let cap = 2
            + usize::from(self.event_created.is_some())
            + usize::from(self.location.is_some())
            + usize::from(self.hub_at_us.is_some());
        let mut map = serde_json::Map::with_capacity(cap);
        map.insert("sessionID".to_owned(), Value::String(self.session_id.clone()));
        map.insert(
            "assistantMessageID".to_owned(),
            Value::String(self.assistant_message_id.clone()),
        );
        if let Some(created) = self.event_created {
            map.insert("eventCreated".to_owned(), created.into());
        }
        if let Some(loc) = &self.location {
            map.insert("eventLocation".to_owned(), loc.to_value());
        }
        if let Some(hub_at) = self.hub_at_us {
            map.insert(super::super::hub::HUB_AT.to_owned(), hub_at.into());
        }
        Value::Object(map)
    }

    pub fn heap_bytes(&self) -> usize {
        self.session_id
            .capacity()
            .saturating_add(self.assistant_message_id.capacity())
            .saturating_add(self.location.as_ref().map_or(0, EventLocation::heap_bytes))
    }
}

/// Hot SSE text/reasoning part lifecycle kind decoded without a `serde_json::Value` DOM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartLifecycleKind {
    TextStarted,
    TextEnded,
    ReasoningStarted,
    ReasoningEnded,
}

impl PartLifecycleKind {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TextStarted => "session.text.started",
            Self::TextEnded => "session.text.ended",
            Self::ReasoningStarted => "session.reasoning.started",
            Self::ReasoningEnded => "session.reasoning.ended",
        }
    }

    #[inline]
    pub const fn is_text(self) -> bool {
        matches!(self, Self::TextStarted | Self::TextEnded)
    }

    #[inline]
    pub const fn is_ended(self) -> bool {
        matches!(self, Self::TextEnded | Self::ReasoningEnded)
    }
}

/// Zero-DOM `session.{text,reasoning}.{started,ended}` SSE frame carrying the optional final body
/// as a single owned `String` (zero `IndexMap` DOM) and optional raw `native` JSON slice for lazy
/// lossless `to_value()` materialization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamPartLifecycle {
    pub kind: PartLifecycleKind,
    pub session_id: String,
    pub assistant_message_id: String,
    pub ordinal: Option<u64>,
    pub part_id: Option<String>,
    pub text: Option<String>,
    /// `true` when the wire frame carried `text` but the SSE worker skipped cloning it because
    /// the session was unwatched and no consumer requested raw part-lifecycle payloads.
    pub text_omitted: bool,
    /// `true` when the wire frame carried `native` but the SSE worker omitted `raw_native`
    /// because no consumer requested raw part-lifecycle payloads.
    pub native_omitted: bool,
    pub text_phase: Option<model::TextPhase>,
    pub raw_native: Option<Arc<str>>,
    pub location: Option<EventLocation>,
    pub hub_at_us: Option<u64>,
}

impl StreamPartLifecycle {
    #[inline]
    pub const fn event_type(&self) -> &'static str {
        self.kind.as_str()
    }

    /// Materializes the exact wire JSON `data` object lazily for subscribing plugins or fixtures.
    pub fn to_value(&self) -> Value {
        let cap = 2
            + usize::from(self.ordinal.is_some())
            + usize::from(self.part_id.is_some())
            + usize::from(self.text.is_some())
            + usize::from(self.raw_native.is_some())
            + usize::from(self.location.is_some())
            + usize::from(self.hub_at_us.is_some());
        let mut map = serde_json::Map::with_capacity(cap);
        map.insert("sessionID".to_owned(), Value::String(self.session_id.clone()));
        map.insert(
            "assistantMessageID".to_owned(),
            Value::String(self.assistant_message_id.clone()),
        );
        if let Some(ord) = self.ordinal {
            map.insert("ordinal".to_owned(), Value::Number(ord.into()));
        }
        if let Some(pid) = &self.part_id {
            map.insert("partID".to_owned(), Value::String(pid.clone()));
        }
        if let Some(text) = &self.text {
            map.insert("text".to_owned(), Value::String(text.clone()));
        }
        if let Some(raw) = self.raw_native.as_deref()
            && let Ok(v) = crate::json::from_str::<Value>(raw)
        {
            map.insert("native".to_owned(), v);
        }
        if let Some(loc) = &self.location {
            map.insert("eventLocation".to_owned(), loc.to_value());
        }
        if let Some(hub_at) = self.hub_at_us {
            map.insert(super::super::hub::HUB_AT.to_owned(), hub_at.into());
        }
        Value::Object(map)
    }

    pub fn heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        let native_bytes = self.raw_native.as_ref().map_or(0, |r| {
            if seen.insert(Arc::as_ptr(r).cast::<()>() as usize) {
                r.len()
            } else {
                0
            }
        });
        self.session_id
            .capacity()
            .saturating_add(self.assistant_message_id.capacity())
            .saturating_add(self.part_id.as_ref().map_or(0, String::capacity))
            .saturating_add(self.text.as_ref().map_or(0, String::capacity))
            .saturating_add(native_bytes)
            .saturating_add(self.location.as_ref().map_or(0, EventLocation::heap_bytes))
    }
}

/// Zero-DOM `session.usage.updated` SSE frame carrying exact numeric `cost` and `tokens` without
/// building a `serde_json::Value` DOM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamUsageUpdated {
    pub session_id: String,
    pub cost: Option<serde_json::Number>,
    pub tokens: Option<model::Tokens>,
    pub location: Option<EventLocation>,
    pub hub_at_us: Option<u64>,
}

impl StreamUsageUpdated {
    #[inline]
    pub const fn event_type(&self) -> &'static str {
        "session.usage.updated"
    }

    #[inline]
    pub fn cost_f64(&self) -> Option<f64> {
        self.cost.as_ref().and_then(serde_json::Number::as_f64)
    }

    /// Materializes the exact wire JSON `data` object lazily for subscribing plugins or fixtures.
    pub fn to_value(&self) -> Value {
        let cap = 1
            + usize::from(self.cost.is_some())
            + usize::from(self.tokens.is_some())
            + usize::from(self.location.is_some())
            + usize::from(self.hub_at_us.is_some());
        let mut map = serde_json::Map::with_capacity(cap);
        map.insert("sessionID".to_owned(), Value::String(self.session_id.clone()));
        if let Some(cost) = &self.cost {
            map.insert("cost".to_owned(), Value::Number(cost.clone()));
        }
        if let Some(t) = self.tokens {
            let mut cache = serde_json::Map::with_capacity(2);
            cache.insert("read".to_owned(), Value::Number(t.cache_read.into()));
            cache.insert("write".to_owned(), Value::Number(t.cache_write.into()));
            let mut tokens = serde_json::Map::with_capacity(4);
            tokens.insert("input".to_owned(), Value::Number(t.input.into()));
            tokens.insert("output".to_owned(), Value::Number(t.output.into()));
            tokens.insert("reasoning".to_owned(), Value::Number(t.reasoning.into()));
            tokens.insert("cache".to_owned(), Value::Object(cache));
            map.insert("tokens".to_owned(), Value::Object(tokens));
        }
        if let Some(loc) = &self.location {
            map.insert("eventLocation".to_owned(), loc.to_value());
        }
        if let Some(hub_at) = self.hub_at_us {
            map.insert(super::super::hub::HUB_AT.to_owned(), hub_at.into());
        }
        Value::Object(map)
    }

    pub fn heap_bytes(&self) -> usize {
        self.session_id
            .capacity()
            .saturating_add(self.location.as_ref().map_or(0, EventLocation::heap_bytes))
    }
}

/// Tool lifecycle SSE event kind decoded without a `serde_json::Value` DOM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolEventKind {
    InputStarted,
    Called,
    Success,
    Failed,
}

impl ToolEventKind {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InputStarted => "session.tool.input.started",
            Self::Called => "session.tool.called",
            Self::Success => "session.tool.success",
            Self::Failed => "session.tool.failed",
        }
    }
}

/// Worker-prepared SSE `session.tool.input.started` / `session.tool.called` /
/// `session.tool.success` / `session.tool.failed` event carrying pre-scanned summaries,
/// pre-compressed `ColdStr` fields, and parsed `Vec<Attachment>` so the UI thread installs
/// `ToolPayload` in O(1) without `Value` DOMs or UI-thread compression. When the session was
/// unwatched at parse time, `payload` is `None` (header-only) while retaining the tiny scalars
/// needed by cross-session UI reactions.
pub struct PreparedToolEvent {
    pub kind: ToolEventKind,
    pub session_id: String,
    pub assistant_message_id: String,
    pub id: String,
    /// Tool name carried on the wire event (if present).
    pub wire_name: Option<Box<str>>,
    /// Whether a `session.tool.success` wire `metadata` carried an object `"filediff"` or array
    /// `"files"` (on header-only events, scanned only when `wire_name` does not already imply a
    /// potentially file-mutating tool).
    pub mutates_files_meta: bool,
    /// Bounded list of workspace paths named by a file-mutating `session.tool.success` wire
    /// `metadata` (`filediff.file`, `files[].file`/`filePath`/`movePath`/`path`), without patch
    /// bodies. `None` when the change is unknown or incomplete, so consumers fall back to a
    /// broad invalidation.
    pub mutated_paths: Option<Box<[Box<str>]>>,
    /// Optional single lightweight `(key, value)` scalar extracted from `session.tool.called`
    /// `input` on header-only events so live subagent step labels stay populated without copying
    /// or compressing the full `input` payload.
    pub header_input: Option<(&'static str, Box<str>)>,
    pub location: Option<EventLocation>,
    pub hub_at_us: Option<u64>,
    /// Lossless original wire JSON `"data"` slice preserved for lazy materialization when a
    /// running/dormant plugin or fixture recorder subscribes; `None` when no consumer listens.
    pub raw_data: Option<Arc<str>>,
    pub payload: Option<model::PreparedToolPayload>,
}

impl PreparedToolEvent {
    #[inline]
    pub const fn event_type(&self) -> &'static str {
        self.kind.as_str()
    }

    /// Builds the minimal JSON `data` object needed by UI-thread event reactions (`agent_rows`,
    /// `speech`, `files::watch`, `react_live`) without decompressing large `ColdStr` payloads.
    pub fn lightweight_event_data(&self) -> Value {
        let mut map = serde_json::Map::with_capacity(6);
        map.insert("sessionID".to_owned(), Value::String(self.session_id.clone()));
        map.insert(
            "assistantMessageID".to_owned(),
            Value::String(self.assistant_message_id.clone()),
        );
        map.insert("id".to_owned(), Value::String(self.id.clone()));
        if let Some(name) = self.wire_name.as_deref() {
            map.insert("name".to_owned(), Value::String(name.to_owned()));
        }
        if let Some(loc) = &self.location {
            map.insert("eventLocation".to_owned(), loc.to_value());
        }
        match self.kind {
            ToolEventKind::InputStarted | ToolEventKind::Called => {
                if let Some(
                    model::PreparedToolPayload::InputStarted(called)
                    | model::PreparedToolPayload::Called(called),
                ) = &self.payload
                {
                    let input = called.lightweight_input_value();
                    if !input.is_null() {
                        map.insert("input".to_owned(), input);
                    }
                } else if let Some((k, v)) = &self.header_input {
                    let mut input = serde_json::Map::with_capacity(1);
                    input.insert((*k).to_owned(), Value::String(v.as_ref().to_owned()));
                    map.insert("input".to_owned(), Value::Object(input));
                }
            }
            ToolEventKind::Success if self.mutates_files_meta => {
                let mut meta = serde_json::Map::with_capacity(2);
                meta.insert("filediff".to_owned(), Value::Object(serde_json::Map::new()));
                if let Some(paths) = &self.mutated_paths {
                    let files = paths
                        .iter()
                        .map(|p| {
                            let mut file = serde_json::Map::with_capacity(1);
                            file.insert("file".to_owned(), Value::String(p.to_string()));
                            Value::Object(file)
                        })
                        .collect();
                    meta.insert("files".to_owned(), Value::Array(files));
                }
                map.insert("metadata".to_owned(), Value::Object(meta));
            }
            ToolEventKind::Success | ToolEventKind::Failed => {}
        }
        Value::Object(map)
    }

    /// Lazily materializes the exact lossless wire JSON `data` object (plus `eventLocation`
    /// and `hubAt`) from `raw_data` only when a subscribing plugin or fixture recorder listens.
    pub fn materialize_full_data(&self) -> Option<Value> {
        let raw = self.raw_data.as_deref()?;
        let mut val = crate::json::from_str::<Value>(raw).ok()?;
        if let Some(obj) = val.as_object_mut() {
            if let Some(loc) = &self.location {
                obj.insert("eventLocation".to_owned(), loc.to_value());
            }
            if let Some(hub_at) = self.hub_at_us {
                obj.insert(super::super::hub::HUB_AT.to_owned(), hub_at.into());
            }
        }
        Some(val)
    }

    /// Deduplicated heap bytes owned by `arc` across queues and multi-window `Heard` buffers.
    pub fn heap_bytes_dedup(arc: &Arc<Self>, seen: &mut HashSet<usize>) -> usize {
        if !seen.insert(Arc::as_ptr(arc) as usize) {
            return 0;
        }
        let raw_bytes = arc.raw_data.as_ref().map_or(0, |r| {
            if seen.insert(Arc::as_ptr(r).cast::<()>() as usize) {
                r.len()
            } else {
                0
            }
        });
        std::mem::size_of::<Self>()
            .saturating_add(arc.session_id.capacity())
            .saturating_add(arc.assistant_message_id.capacity())
            .saturating_add(arc.id.capacity())
            .saturating_add(arc.wire_name.as_deref().map_or(0, str::len))
            .saturating_add(arc.header_input.as_ref().map_or(0, |(_, v)| v.len()))
            .saturating_add(arc.location.as_ref().map_or(0, EventLocation::heap_bytes))
            .saturating_add(raw_bytes)
            .saturating_add(arc.payload.as_ref().map_or(0, model::PreparedToolPayload::heap_bytes))
    }
}
