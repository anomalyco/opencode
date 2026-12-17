//! SSE event-block framing, HTTP/1.1 transfer decoding, and native `/api/event` connect handshake.
//!
//! Accumulates multi-line `data:` fields until a blank line (`\n\n` boundary), treats malformed
//! JSON as a stream error triggering reconnect/resync (`packages/client/src/promise/generated/client.ts:503-518`),
//! and enforces the 2 s `CONNECT_TIMEOUT` handshake deadline from request start until
//! `server.connected` arrives (`packages/client/src/solid/connection.ts:32,81-109`).

use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::Arc;

use serde_json::Value;

use super::{
    EventLocation, Incoming, PreparedToolEvent, StreamDelta, StreamPartLifecycle, StreamStep,
    StreamUsageUpdated,
};
use crate::model::{
    PreparedToolCalled, PreparedToolFinish, PreparedToolPayload, PreparedToolProgress, TextPhase,
};
use crate::wire_error::{WireError, WireKind};

#[cfg(not(target_arch = "wasm32"))]
mod dial;
mod framing;

#[cfg(not(target_arch = "wasm32"))]
pub(super) use dial::{ConnectedSse, dial_sse};
use framing::{
    BorrowedDelta, BorrowedEvent, BorrowedLocation, BorrowedPartLifecycle, BorrowedStepStreamed,
    BorrowedToolEvent, BorrowedToolProgress, BorrowedUsageUpdated, DeltaKind, ToolEventKind,
    try_parse_borrowed,
};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use framing::{ChunkState, ChunkStep, SseLineBuffer, down};

/// Maximum buffered size for one SSE line or assembled multi-line `data:` event payload.
pub(super) const FRAME_LIMIT: usize = 32 << 20;

/// Capacity above which an idle line/frame buffer shrinks back down to [`LINE_SHRINK_FLOOR`].
pub(super) const LINE_SHRINK_TRIGGER: usize = 64 * 1024;
/// Retained floor after shrinking an oversized line/frame buffer (`8 KiB` hysteresis).
pub(super) const LINE_SHRINK_FLOOR: usize = 8 * 1024;

/// Bounded per-stream `(session_id, assistant_message_id, call_id) -> tool_name` cache so
/// `session.tool.called` / `success` / `failed` frames that omit `"name"` (named earlier by
/// `session.tool.input.started`) know the exact tool name for `wire_scan` / `calls_scan` without
/// cross-session `call_id` collisions on multiplexed server streams.
const MAX_TOOL_NAME_CACHE: usize = 64;

#[derive(Default)]
struct ToolNameCache {
    entries: VecDeque<(String, String, String, String)>,
}

impl ToolNameCache {
    fn insert(&mut self, sid: &str, mid: &str, id: &str, name: &str) {
        if sid.is_empty() || mid.is_empty() || id.is_empty() || name.is_empty() {
            return;
        }
        if let Some((_, _, _, existing)) = self
            .entries
            .iter_mut()
            .find(|(s, m, k, _)| s == sid && m == mid && k == id)
        {
            if existing != name {
                existing.clear();
                existing.push_str(name);
            }
            return;
        }
        if self.entries.len() >= MAX_TOOL_NAME_CACHE {
            self.entries.pop_front();
        }
        self.entries
            .push_back((sid.to_owned(), mid.to_owned(), id.to_owned(), name.to_owned()));
    }

    fn get(&self, sid: &str, mid: &str, id: &str) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find_map(|(s, m, k, v)| (s == sid && m == mid && k == id).then_some(v.as_str()))
    }

    fn take(&mut self, sid: &str, mid: &str, id: &str) -> Option<String> {
        let pos = self
            .entries
            .iter()
            .rposition(|(s, m, k, _)| s == sid && m == mid && k == id)?;
        self.entries.remove(pos).map(|(_, _, _, v)| v)
    }

    fn remove(&mut self, sid: &str, mid: &str, id: &str) {
        if let Some(pos) = self
            .entries
            .iter()
            .rposition(|(s, m, k, _)| s == sid && m == mid && k == id)
        {
            self.entries.remove(pos);
        }
    }
}

fn owned_location(loc: BorrowedLocation<'_>) -> EventLocation {
    EventLocation {
        directory: loc.directory.into_owned(),
        workspace_id: loc.workspace_id.map(Cow::into_owned),
    }
}

/// Owned delta payload buffered while coalescing consecutive same-key delta frames within one
/// socket read chunk before emitting a single zero-DOM `Incoming::Delta`.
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

    pub(super) fn matches(&self, next: &BorrowedDelta<'_>) -> bool {
        self.kind == next.kind
            && self.ordinal == next.ordinal
            && self.session_id == next.session_id.as_ref()
            && self.assistant_message_id == next.assistant_message_id.as_ref()
            && self.part_id.as_deref() == next.part_id.as_deref()
            && self.location.as_ref().map(|l| (l.directory.as_str(), l.workspace_id.as_deref()))
                == next.location.as_ref().map(|l| (l.directory.as_ref(), l.workspace_id.as_deref()))
    }

    pub(super) fn push_delta(&mut self, more: &str) {
        self.delta.push_str(more);
    }

    pub(super) fn into_incoming(self) -> Incoming {
        Incoming::Delta(StreamDelta {
            kind: self.kind,
            session_id: self.session_id,
            assistant_message_id: self.assistant_message_id,
            ordinal: self.ordinal,
            part_id: self.part_id,
            delta: self.delta,
            location: self.location,
            hub_at_us: None,
        })
    }
}

/// Borrowed parsed SSE event produced before recycling [`FrameAccumulator`]'s payload buffer.
pub(super) enum ParsedFrame<'a> {
    Delta(BorrowedDelta<'a>),
    StepStreamed(BorrowedStepStreamed<'a>),
    Other(Incoming),
}

impl ParsedFrame<'_> {
    pub(super) fn into_incoming(self) -> Incoming {
        match self {
            Self::Delta(delta) => OwnedDelta::from_borrowed(delta).into_incoming(),
            Self::StepStreamed(step) => Incoming::StepStreamed(StreamStep {
                event_created: step.event_created,
                session_id: step.session_id.into_owned(),
                assistant_message_id: step.assistant_message_id.into_owned(),
                location: step.location.map(owned_location),
                hub_at_us: None,
            }),
            Self::Other(incoming) => incoming,
        }
    }
}

enum AccumulatorState {
    /// No `data:` lines buffered in the current SSE event block.
    Idle { buf: String },
    /// One or more `data:` lines buffered, awaiting a blank-line terminator.
    Collecting { data: String },
}

/// Explicit SSE event-block accumulator (`packages/client/src/promise/generated/client.ts:503-518`):
/// collects `data:` lines until a blank line (`\n\n` boundary), joins them with `\n`, retains a
/// bounded reusable buffer (`8 KiB` hysteresis), tracks open tool call names for worker-side
/// `PreparedToolEvent` construction, and fails the stream on malformed JSON or oversized payloads
/// so reconnect/resync runs.
pub(super) struct FrameAccumulator {
    state: AccumulatorState,
    tool_names: ToolNameCache,
}

impl FrameAccumulator {
    pub(super) fn new() -> Self {
        Self {
            state: AccumulatorState::Idle { buf: String::new() },
            tool_names: ToolNameCache::default(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn shrink_idle(&mut self) {
        if let AccumulatorState::Idle { buf } = &mut self.state
            && buf.capacity() > LINE_SHRINK_FLOOR
        {
            buf.clear();
            buf.shrink_to(LINE_SHRINK_FLOOR);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn estimated_bytes(&self) -> usize {
        let buf_cap = match &self.state {
            AccumulatorState::Idle { buf } => buf.capacity(),
            AccumulatorState::Collecting { data } => data.capacity(),
        };
        let tool_bytes = self.tool_names.entries.iter().fold(
            self.tool_names
                .entries
                .capacity()
                .saturating_mul(size_of::<(String, String, String, String)>()),
            |acc, (s, m, k, v)| {
                acc.saturating_add(s.capacity())
                    .saturating_add(m.capacity())
                    .saturating_add(k.capacity())
                    .saturating_add(v.capacity())
            },
        );
        buf_cap.saturating_add(tool_bytes)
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
            let prev = std::mem::replace(&mut self.state, AccumulatorState::Idle { buf: String::new() });
            let AccumulatorState::Collecting { mut data } = prev else {
                self.state = prev;
                return Ok(None);
            };
            let outcome = match parse_payload_borrowed(&data, &mut self.tool_names) {
                Ok(Some(frame)) => on_frame(frame).map(Some),
                Ok(None) => Ok(None),
                Err(err) => Err(err),
            };
            data.clear();
            if data.capacity() > LINE_SHRINK_TRIGGER {
                data.shrink_to(LINE_SHRINK_FLOOR);
            }
            self.state = AccumulatorState::Idle { buf: data };
            return outcome;
        }
        let Some(rest) = line.strip_prefix("data:") else {
            return Ok(None);
        };
        // WHATWG EventSource: strip at most one leading ASCII space after `data:`.
        let value = rest.strip_prefix(' ').unwrap_or(rest);
        match std::mem::replace(&mut self.state, AccumulatorState::Idle { buf: String::new() }) {
            AccumulatorState::Idle { mut buf } => {
                if value.len() > FRAME_LIMIT {
                    shrink_buf(&mut buf);
                    self.state = AccumulatorState::Idle { buf };
                    return Err(too_large());
                }
                buf.clear();
                buf.push_str(value);
                self.state = AccumulatorState::Collecting { data: buf };
            }
            AccumulatorState::Collecting { mut data } => {
                if data.len().saturating_add(1).saturating_add(value.len()) > FRAME_LIMIT {
                    shrink_buf(&mut data);
                    self.state = AccumulatorState::Idle { buf: data };
                    return Err(too_large());
                }
                data.push('\n');
                data.push_str(value);
                self.state = AccumulatorState::Collecting { data };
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

fn prepare_tool_progress(tp: BorrowedToolProgress<'_>, tool_names: &ToolNameCache) -> Incoming {
    let clean = crate::json::sanitize_str(tp.raw_metadata);
    let raw_metadata: Arc<str> = Arc::from(clean.as_ref());
    let known = tool_names.get(&tp.session_id, &tp.assistant_message_id, &tp.id);
    let prepared = raw_metadata
        .trim_start()
        .starts_with('{')
        .then(|| Arc::new(PreparedToolProgress::build(known, &raw_metadata)));
    Incoming::ToolProgress {
        session_id: tp.session_id.into_owned(),
        assistant_message_id: tp.assistant_message_id.into_owned(),
        id: tp.id.into_owned(),
        location: tp.location.map(owned_location),
        raw_metadata,
        prepared,
    }
}

#[derive(Default)]
struct WireNativePhase(Option<TextPhase>);

crate::json::lenient::map_visitor!('de, WireNativePhase, WireNativePhase(None), |map| {
    let mut phase = None;
    while let Some(k) = map.next_key::<crate::json::lenient::KeyStr<'de>>()? {
        if &*k == "phase" {
            phase = map
                .next_value::<crate::json::lenient::Atom<'de>>()?
                .as_str()
                .and_then(TextPhase::from_str);
        } else {
            map.next_value::<serde::de::IgnoredAny>()?;
        }
    }
    Ok(WireNativePhase(phase))
});

fn prepare_part_lifecycle(lc: BorrowedPartLifecycle<'_>) -> Incoming {
    let (text_phase, raw_native) = match lc.raw_native {
        Some(raw) => {
            let clean = crate::json::sanitize_str(raw);
            let phase = lc
                .kind
                .is_text()
                .then(|| serde_json::from_str::<WireNativePhase>(&clean).ok().and_then(|p| p.0))
                .flatten();
            (phase, Some(Arc::from(clean.as_ref())))
        }
        None => (None, None),
    };
    Incoming::PartLifecycle(StreamPartLifecycle {
        kind: lc.kind,
        session_id: lc.session_id.into_owned(),
        assistant_message_id: lc.assistant_message_id.into_owned(),
        ordinal: lc.ordinal,
        part_id: lc.part_id.map(Cow::into_owned),
        text: lc.text.map(Cow::into_owned),
        text_phase,
        raw_native,
        location: lc.location.map(owned_location),
        hub_at_us: None,
    })
}

fn prepare_usage_updated(u: BorrowedUsageUpdated<'_>) -> Incoming {
    Incoming::UsageUpdated(StreamUsageUpdated {
        session_id: u.session_id.into_owned(),
        cost: u.cost,
        tokens: u.tokens,
        location: u.location.map(owned_location),
        hub_at_us: None,
    })
}

fn prepare_tool_event(te: BorrowedToolEvent<'_>, tool_names: &mut ToolNameCache) -> Incoming {
    let wire_name = te.name.as_deref().map(Box::<str>::from);
    let payload = match te.kind {
        ToolEventKind::InputStarted => {
            let known = if let Some(n) = te.name.as_deref().filter(|s| !s.is_empty()) {
                tool_names.insert(&te.session_id, &te.assistant_message_id, &te.id, n);
                Some(n)
            } else {
                tool_names.get(&te.session_id, &te.assistant_message_id, &te.id)
            };
            PreparedToolPayload::InputStarted(PreparedToolCalled::build(
                wire_name,
                known,
                te.raw_input,
            ))
        }
        ToolEventKind::Called => {
            let known = if let Some(n) = te.name.as_deref().filter(|s| !s.is_empty()) {
                tool_names.insert(&te.session_id, &te.assistant_message_id, &te.id, n);
                Some(n)
            } else {
                tool_names.get(&te.session_id, &te.assistant_message_id, &te.id)
            };
            PreparedToolPayload::Called(PreparedToolCalled::build(wire_name, known, te.raw_input))
        }
        ToolEventKind::Success | ToolEventKind::Failed => {
            let cached = tool_names.take(&te.session_id, &te.assistant_message_id, &te.id);
            let known = te
                .name
                .as_deref()
                .filter(|s| !s.is_empty())
                .or(cached.as_deref());
            PreparedToolPayload::Finished(PreparedToolFinish::build(
                te.kind == ToolEventKind::Success,
                wire_name,
                known,
                te.raw_metadata,
                te.raw_content,
                te.raw_error,
            ))
        }
    };
    let clean_raw = crate::json::sanitize_str(te.raw_data);
    Incoming::ToolEvent(Arc::new(PreparedToolEvent {
        session_id: te.session_id.into_owned(),
        assistant_message_id: te.assistant_message_id.into_owned(),
        id: te.id.into_owned(),
        location: te.location.map(owned_location),
        hub_at_us: None,
        raw_data: Some(Arc::from(clean_raw.as_ref())),
        payload,
    }))
}

/// Parses one complete SSE JSON payload (`packages/client/src/promise/generated/client.ts:503-518`),
/// using the zero-DOM borrowed fast path for standard `session.text.delta`,
/// `session.reasoning.delta`, `session.step.streamed`, `session.tool.progress`,
/// `session.tool.called`, `session.tool.success`, `session.tool.failed`, and
/// `server.heartbeat` frames and falling back losslessly to `serde_json::Value` for every other
/// event or non-standard shape.
fn parse_payload_borrowed<'a>(
    payload: &'a str,
    tool_names: &mut ToolNameCache,
) -> Result<Option<ParsedFrame<'a>>, WireError> {
    if let Some(borrowed) = try_parse_borrowed(payload) {
        return Ok(match borrowed {
            BorrowedEvent::Ignore => None,
            BorrowedEvent::Delta(delta) => Some(ParsedFrame::Delta(delta)),
            BorrowedEvent::StepStreamed(step) => Some(ParsedFrame::StepStreamed(step)),
            BorrowedEvent::PartLifecycle(lc) => {
                Some(ParsedFrame::Other(prepare_part_lifecycle(lc)))
            }
            BorrowedEvent::UsageUpdated(usage) => {
                Some(ParsedFrame::Other(prepare_usage_updated(usage)))
            }
            BorrowedEvent::ToolProgress(tp) => {
                Some(ParsedFrame::Other(prepare_tool_progress(tp, tool_names)))
            }
            BorrowedEvent::ToolEvent(te) => {
                Some(ParsedFrame::Other(prepare_tool_event(te, tool_names)))
            }
        });
    }
    let ev = parse_payload_value(payload)?;
    if let Some(Incoming::Event { ty, data }) = &ev {
        match ty.as_str() {
            "session.tool.input.started" | "session.tool.called" => {
                if let (Some(sid), Some(mid), Some(id), Some(name)) = (
                    data["sessionID"].as_str(),
                    data["assistantMessageID"].as_str(),
                    data["id"].as_str(),
                    data["name"].as_str(),
                ) {
                    tool_names.insert(sid, mid, id, name);
                }
            }
            "session.tool.success" | "session.tool.failed" => {
                if let (Some(sid), Some(mid), Some(id)) = (
                    data["sessionID"].as_str(),
                    data["assistantMessageID"].as_str(),
                    data["id"].as_str(),
                ) {
                    tool_names.remove(sid, mid, id);
                }
            }
            _ => {}
        }
    }
    Ok(ev.map(ParsedFrame::Other))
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
    // Match the server's step boundaries, including streamed frames that miss the fast path.
    if matches!(ty.as_str(), "session.step.first-token" | "session.step.streamed")
        && let Some(created) = v.get("created").and_then(framing::created_ms)
        && data.is_object()
    {
        data["eventCreated"] = created.into();
    }
    // Inbox admission time, so a local optimistic row keeps a real timestamp on its echo.
    if ty.starts_with("session.inbox.")
        && let Some(created) = v.get("created").and_then(framing::created_ms)
        && data.is_object()
    {
        data["eventCreated"] = created.into();
    }
    // The location an event is about (a branch change's folder, the location `location.shutdown`
    // evicted, a location-scoped catalog update).
    let location = v["location"].take();
    if !location.is_null() && (data.is_object() || data.is_null()) {
        data["eventLocation"] = location;
    }
    Ok(Some(Incoming::Event { ty, data }))
}

/// Feeds one real SSE wire block through the line accumulator for unit tests.
#[cfg(test)]
pub(crate) fn parse_sse_for_test(wire: &str) -> Result<Option<Incoming>, WireError> {
    let mut acc = FrameAccumulator::new();
    let mut out = None;
    for line in wire.split('\n') {
        if let Some(frame) = acc.step_borrowed(line, |frame| Ok(frame.into_incoming()))? {
            out = Some(frame);
        }
    }
    Ok(out)
}
