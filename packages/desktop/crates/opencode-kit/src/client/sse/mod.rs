//! SSE event-block framing, HTTP/1.1 transfer decoding, and native `/api/event` connect handshake.
//!
//! Accumulates multi-line `data:` fields until a blank line (`\n\n` boundary), treats malformed
//! JSON as a stream error triggering reconnect/resync (`packages/client/src/promise/generated/client.ts:503-518`),
//! and enforces the 2 s `CONNECT_TIMEOUT` handshake deadline from request start until
//! `server.connected` arrives (`packages/client/src/solid/connection.ts:32,81-109`).

use std::borrow::Cow;
use std::sync::Arc;

use serde_json::{Map, Value};

use super::{EventLocation, Incoming};
use crate::wire_error::{WireError, WireKind};

#[cfg(not(target_arch = "wasm32"))]
mod dial;
mod framing;

#[cfg(not(target_arch = "wasm32"))]
pub(super) use dial::{ConnectedSse, dial_sse};
use framing::{
    BorrowedDelta, BorrowedEvent, BorrowedLocation, BorrowedStepStreamed, BorrowedToolProgress,
    DeltaKind, try_parse_borrowed,
};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use framing::{ChunkState, ChunkStep, SseLineBuffer, down};

/// Maximum buffered size for one SSE line or assembled multi-line `data:` event payload.
pub(super) const FRAME_LIMIT: usize = 32 << 20;

/// Capacity above which an idle line/frame buffer shrinks back down to [`LINE_SHRINK_FLOOR`].
const LINE_SHRINK_TRIGGER: usize = 64 * 1024;
/// Retained floor after shrinking an oversized line/frame buffer (`8 KiB` hysteresis).
const LINE_SHRINK_FLOOR: usize = 8 * 1024;

fn owned_location(loc: BorrowedLocation<'_>) -> EventLocation {
    EventLocation {
        directory: loc.directory.into_owned(),
        workspace_id: loc.workspace_id.map(Cow::into_owned),
    }
}

fn insert_event_location(map: &mut Map<String, Value>, location: Option<EventLocation>) {
    if let Some(loc_in) = location {
        let mut loc = Map::with_capacity(1 + usize::from(loc_in.workspace_id.is_some()));
        loc.insert("directory".to_owned(), Value::String(loc_in.directory));
        if let Some(ws) = loc_in.workspace_id {
            loc.insert("workspaceID".to_owned(), Value::String(ws));
        }
        map.insert("eventLocation".to_owned(), Value::Object(loc));
    }
}

/// Owned delta payload buffered while coalescing consecutive same-key delta frames within one
/// socket read chunk before materializing a single `Incoming::Event`.
pub(super) struct OwnedDelta {
    kind: DeltaKind,
    location: Option<EventLocation>,
    session_id: String,
    assistant_message_id: String,
    ordinal: Option<u64>,
    part_id: Option<String>,
    delta: String,
}

impl OwnedDelta {
    pub(super) fn from_borrowed(frame: BorrowedDelta<'_>) -> Self {
        Self {
            kind: frame.kind,
            location: frame.location.map(owned_location),
            session_id: frame.session_id.into_owned(),
            assistant_message_id: frame.assistant_message_id.into_owned(),
            ordinal: frame.ordinal,
            part_id: frame.part_id.map(Cow::into_owned),
            delta: frame.delta.into_owned(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn matches(&self, next: &BorrowedDelta<'_>) -> bool {
        self.kind == next.kind
            && self.ordinal == next.ordinal
            && self.session_id == next.session_id.as_ref()
            && self.assistant_message_id == next.assistant_message_id.as_ref()
            && self.part_id.as_deref() == next.part_id.as_deref()
            && self.location.as_ref().map(|l| (l.directory.as_str(), l.workspace_id.as_deref()))
                == next.location.as_ref().map(|l| (l.directory.as_ref(), l.workspace_id.as_deref()))
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn push_delta(&mut self, more: &str) {
        self.delta.push_str(more);
    }

    pub(super) fn into_incoming(self) -> Incoming {
        let cap = 3
            + usize::from(self.ordinal.is_some())
            + usize::from(self.part_id.is_some())
            + usize::from(self.location.is_some());
        let mut map = Map::with_capacity(cap);
        map.insert("sessionID".to_owned(), Value::String(self.session_id));
        map.insert("assistantMessageID".to_owned(), Value::String(self.assistant_message_id));
        if let Some(ord) = self.ordinal {
            map.insert("ordinal".to_owned(), Value::Number(ord.into()));
        }
        if let Some(pid) = self.part_id {
            map.insert("partID".to_owned(), Value::String(pid));
        }
        map.insert("delta".to_owned(), Value::String(self.delta));
        insert_event_location(&mut map, self.location);
        Incoming::Event { ty: self.kind.as_str().to_owned(), data: Value::Object(map) }
    }
}

/// Borrowed parsed SSE event produced before recycling [`FrameAccumulator`]'s payload buffer.
pub(super) enum ParsedFrame<'a> {
    Delta(BorrowedDelta<'a>),
    StepStreamed(BorrowedStepStreamed<'a>),
    ToolProgress(BorrowedToolProgress<'a>),
    Other(Incoming),
}

impl ParsedFrame<'_> {
    pub(super) fn into_incoming(self) -> Incoming {
        match self {
            Self::Delta(delta) => OwnedDelta::from_borrowed(delta).into_incoming(),
            Self::StepStreamed(step) => {
                let location = step.location.map(owned_location);
                let cap = 2 + usize::from(location.is_some());
                let mut map = Map::with_capacity(cap);
                map.insert("sessionID".to_owned(), Value::String(step.session_id.into_owned()));
                map.insert("assistantMessageID".to_owned(), Value::String(step.assistant_message_id.into_owned()));
                insert_event_location(&mut map, location);
                Incoming::Event { ty: "session.step.streamed".to_owned(), data: Value::Object(map) }
            }
            Self::ToolProgress(tp) => {
                let clean = crate::json::sanitize_str(tp.raw_metadata);
                Incoming::ToolProgress {
                    session_id: tp.session_id.into_owned(),
                    assistant_message_id: tp.assistant_message_id.into_owned(),
                    id: tp.id.into_owned(),
                    location: tp.location.map(owned_location),
                    raw_metadata: Arc::from(clean.as_ref()),
                }
            }
            Self::Other(incoming) => incoming,
        }
    }
}

/// Explicit SSE event-block accumulator (`packages/client/src/promise/generated/client.ts:503-518`):
/// collects `data:` lines until a blank line (`\n\n` boundary), joins them with `\n`, retains a
/// bounded reusable buffer (`8 KiB` hysteresis), and fails the stream on malformed JSON or
/// oversized payloads so reconnect/resync runs.
pub(super) enum FrameAccumulator {
    /// No `data:` lines buffered in the current SSE event block.
    Idle { buf: String },
    /// One or more `data:` lines buffered, awaiting a blank-line terminator.
    Collecting { data: String },
}

#[cfg(target_arch = "wasm32")]
pub(super) enum FrameOutcome {
    /// Still collecting, or an ignored comment / empty block / `server.heartbeat`.
    None,
    /// A parsed non-heartbeat event ready for `stream_step`.
    Event(Incoming),
    /// Malformed JSON or oversized payload: abort this stream so reconnect/resync runs.
    Error(WireError),
}

impl FrameAccumulator {
    pub(super) fn new() -> Self {
        Self::Idle { buf: String::new() }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn shrink_idle(&mut self) {
        if let Self::Idle { buf } = self
            && buf.capacity() > LINE_SHRINK_FLOOR
        {
            buf.clear();
            buf.shrink_to(LINE_SHRINK_FLOOR);
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn step(&mut self, line: &str) -> FrameOutcome {
        match self.step_borrowed(line, |frame| Ok(frame.into_incoming())) {
            Ok(Some(event)) => FrameOutcome::Event(event),
            Ok(None) => FrameOutcome::None,
            Err(err) => FrameOutcome::Error(err),
        }
    }

    /// Steps the accumulator with one complete SSE line. When a blank line terminates a buffered
    /// `data:` block, passes the borrowed [`ParsedFrame`] to `on_frame` before clearing and
    /// reusing the internal payload buffer so consecutive deltas can coalesce with zero DOM work.
    pub(super) fn step_borrowed<R>(
        &mut self,
        line: &str,
        on_frame: impl FnOnce(ParsedFrame<'_>) -> Result<R, WireError>,
    ) -> Result<Option<R>, WireError> {
        if line.is_empty() {
            let prev = std::mem::replace(self, Self::Idle { buf: String::new() });
            let Self::Collecting { mut data } = prev else {
                *self = prev;
                return Ok(None);
            };
            let outcome = match parse_payload_borrowed(&data) {
                Ok(Some(frame)) => on_frame(frame).map(Some),
                Ok(None) => Ok(None),
                Err(err) => Err(err),
            };
            data.clear();
            if data.capacity() > LINE_SHRINK_TRIGGER {
                data.shrink_to(LINE_SHRINK_FLOOR);
            }
            *self = Self::Idle { buf: data };
            return outcome;
        }
        let Some(rest) = line.strip_prefix("data:") else {
            return Ok(None);
        };
        // WHATWG EventSource: strip at most one leading ASCII space after `data:`.
        let value = rest.strip_prefix(' ').unwrap_or(rest);
        match std::mem::replace(self, Self::Idle { buf: String::new() }) {
            Self::Idle { mut buf } => {
                if value.len() > FRAME_LIMIT {
                    shrink_buf(&mut buf);
                    *self = Self::Idle { buf };
                    return Err(too_large());
                }
                buf.clear();
                buf.push_str(value);
                *self = Self::Collecting { data: buf };
            }
            Self::Collecting { mut data } => {
                if data.len().saturating_add(1).saturating_add(value.len()) > FRAME_LIMIT {
                    shrink_buf(&mut data);
                    *self = Self::Idle { buf: data };
                    return Err(too_large());
                }
                data.push('\n');
                data.push_str(value);
                *self = Self::Collecting { data };
            }
        }
        Ok(None)
    }
}

fn shrink_buf(buf: &mut String) {
    buf.clear();
    if buf.capacity() > LINE_SHRINK_FLOOR {
        buf.shrink_to(LINE_SHRINK_FLOOR);
    }
}

#[cold]
#[inline(never)]
fn too_large() -> WireError {
    WireError::new("GET", "/api/event", WireKind::TooLarge { limit: FRAME_LIMIT as u64, length: None })
}

#[cold]
#[inline(never)]
fn invalid_json_err(err: serde_json::Error) -> WireError {
    WireError::new("GET", "/api/event", WireKind::Dropped(format!("invalid JSON in event stream: {err}")))
}

/// Parses one complete SSE JSON payload (`packages/client/src/promise/generated/client.ts:503-518`),
/// using the zero-DOM borrowed fast path for standard `session.text.delta`,
/// `session.reasoning.delta`, `session.step.streamed`, `session.tool.progress`, and
/// `server.heartbeat` frames and falling back losslessly to `serde_json::Value` for every other
/// event or non-standard shape.
fn parse_payload_borrowed(payload: &str) -> Result<Option<ParsedFrame<'_>>, WireError> {
    if let Some(borrowed) = try_parse_borrowed(payload) {
        return Ok(match borrowed {
            BorrowedEvent::Ignore => None,
            BorrowedEvent::Delta(delta) => Some(ParsedFrame::Delta(delta)),
            BorrowedEvent::StepStreamed(step) => Some(ParsedFrame::StepStreamed(step)),
            BorrowedEvent::ToolProgress(tp) => Some(ParsedFrame::ToolProgress(tp)),
        });
    }
    parse_payload_value(payload).map(|ev| ev.map(ParsedFrame::Other))
}

/// Full `serde_json::Value` fallback parser for general SSE events and any non-standard payloads.
/// Invalid JSON returns a stream error so the worker reconnects and resyncs; empty `type` and
/// `server.heartbeat` return `Ok(None)`.
fn parse_payload_value(payload: &str) -> Result<Option<Incoming>, WireError> {
    let mut v = crate::json::from_str::<Value>(payload).map_err(invalid_json_err)?;
    // Move the owned `type` out of the parsed value instead of copying it; `get_mut` (not
    // `IndexMut`) keeps a non-object payload a quiet `Ok(None)` rather than a panic.
    let Some(Value::String(ty)) = v.get_mut("type").map(Value::take) else {
        return Ok(None);
    };
    if ty.is_empty() || ty == "server.heartbeat" {
        return Ok(None);
    }
    let mut data = v["data"].take();
    // Compaction and notice events keep `eventID`; execution events use `executionEventID` for
    // sound dedup and `Transcript::apply_idle`.
    if let Some(id) = v["id"].as_str() {
        if ty.starts_with("session.compaction.") || ty == "session.shell.started" || crate::model::is_notice_event(&ty) {
            data["eventID"] = id.into();
        } else if ty.starts_with("session.execution.") {
            data["executionEventID"] = id.into();
        }
    }
    // When a request was asked, for the inbox's waiting age.
    if ty.starts_with("session.execution.")
        || matches!(ty.as_str(), "session.created" | "permission.asked" | "form.created" | "session.archived" | "session.unarchived")
    {
        data["eventCreated"] = v["created"].clone();
    }
    // The location an event is about (a branch change's folder, the location `location.shutdown`
    // evicted, a location-scoped catalog update).
    let location = v["location"].take();
    if !location.is_null() && (data.is_object() || data.is_null()) {
        data["eventLocation"] = location;
    }
    Ok(Some(Incoming::Event { ty, data }))
}
