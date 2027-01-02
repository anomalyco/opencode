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
    EventLocation, Incoming, PreparedToolEvent, SseStreamFilter, StreamDelta, StreamPartLifecycle,
    StreamStep, StreamUsageUpdated,
};
use crate::model::{
    PreparedToolCalled, PreparedToolFinish, PreparedToolPayload, PreparedToolProgress, TextPhase,
};
use crate::wire_error::{WireError, WireKind};

#[cfg(not(target_arch = "wasm32"))]
mod dial;
mod framing;
mod mutated_paths;

#[cfg(not(target_arch = "wasm32"))]
pub(super) use dial::{ConnectedSse, ContentEncoding, dial_sse};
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
const MAX_TOOL_NAME_CACHE: usize = 512;

#[derive(Default)]
pub(super) struct ToolNameCache {
    entries: VecDeque<(String, String, String, String)>,
}

impl ToolNameCache {
    pub(super) fn insert(&mut self, sid: &str, mid: &str, id: &str, name: &str) -> bool {
        if sid.is_empty() || mid.is_empty() || id.is_empty() || name.is_empty() {
            return false;
        }
        if let Some((_, _, _, existing)) = self
            .entries
            .iter_mut()
            .find(|(s, m, k, _)| s == sid && m == mid && k == id)
        {
            if existing != name {
                existing.clear();
                existing.push_str(name);
                return true;
            }
            return false;
        }
        if self.entries.len() >= MAX_TOOL_NAME_CACHE {
            self.entries.pop_front();
        }
        self.entries
            .push_back((sid.to_owned(), mid.to_owned(), id.to_owned(), name.to_owned()));
        true
    }

    pub(super) fn get(&self, sid: &str, mid: &str, id: &str) -> Option<&str> {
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

    pub(super) fn remove(&mut self, sid: &str, mid: &str, id: &str) -> bool {
        let Some(pos) = self
            .entries
            .iter()
            .rposition(|(s, m, k, _)| s == sid && m == mid && k == id)
        else {
            return false;
        };
        self.entries.remove(pos);
        if self.entries.is_empty() && self.entries.capacity() > 64 {
            self.entries.shrink_to(0);
        }
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn remove_session(&mut self, sid: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|(s, _, _, _)| s != sid);
        if self.entries.is_empty() && self.entries.capacity() > 64 {
            self.entries.shrink_to(0);
        }
        self.entries.len() != before
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn clear(&mut self) -> bool {
        let had = !self.entries.is_empty() || self.entries.capacity() > 64;
        self.entries.clear();
        if self.entries.capacity() > 64 {
            self.entries.shrink_to(0);
        }
        had
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn estimated_bytes(&self) -> usize {
        self.entries.iter().fold(
            self.entries
                .capacity()
                .saturating_mul(size_of::<(String, String, String, String)>()),
            |acc, (s, m, k, v)| {
                acc.saturating_add(s.capacity())
                    .saturating_add(m.capacity())
                    .saturating_add(k.capacity())
                    .saturating_add(v.capacity())
            },
        )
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
        buf_cap.saturating_add(self.tool_names.estimated_bytes())
    }

    /// Steps the accumulator with one complete SSE line. When a blank line terminates a buffered
    /// `data:` block, passes the borrowed [`ParsedFrame`] to `on_frame` before clearing and
    /// reusing the internal payload buffer so consecutive deltas can coalesce with zero DOM work.
    pub(super) fn step_borrowed<R>(
        &mut self,
        line: &str,
        filter: Option<&SseStreamFilter>,
        on_frame: impl FnOnce(ParsedFrame<'_>) -> Result<R, WireError>,
    ) -> Result<Option<R>, WireError> {
        if line.is_empty() {
            let prev = std::mem::replace(&mut self.state, AccumulatorState::Idle { buf: String::new() });
            let AccumulatorState::Collecting { mut data } = prev else {
                self.state = prev;
                return Ok(None);
            };
            let outcome = match parse_payload_borrowed(&data, &mut self.tool_names, filter) {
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

fn prepare_tool_progress(
    tp: BorrowedToolProgress<'_>,
    tool_names: &ToolNameCache,
    filter: Option<&SseStreamFilter>,
) -> Option<Incoming> {
    let wants_meta = filter.is_none_or(SseStreamFilter::wants_tool_progress_meta);
    let watched = filter.is_none_or(|f| f.is_watched(&tp.session_id));
    if !watched && !wants_meta {
        return None;
    }
    let clean = crate::json::sanitize_str(tp.raw_metadata);
    let is_obj = clean.trim_start().starts_with('{');
    let (raw_metadata, prepared) =
        if watched && is_obj && filter.is_some_and(SseStreamFilter::defers_tool_progress_prep) {
            // `EventHub` scans only the surviving frame after coalescing the entire read turn.
            (Some(Arc::from(clean.as_ref())), None)
        } else {
            let known = watched
                .then(|| tool_names.get(&tp.session_id, &tp.assistant_message_id, &tp.id))
                .flatten();
            let keep_raw = wants_meta || !watched || !is_obj || known.is_none();
            let raw_metadata: Option<Arc<str>> = keep_raw.then(|| Arc::from(clean.as_ref()));
            let prepared = (watched && is_obj).then(|| {
                Arc::new(PreparedToolProgress::build_shared(known, &clean, raw_metadata.as_ref()))
            });
            (raw_metadata, prepared)
        };
    Some(Incoming::ToolProgress {
        session_id: tp.session_id.into_owned(),
        assistant_message_id: tp.assistant_message_id.into_owned(),
        id: tp.id.into_owned(),
        location: tp.location.map(owned_location),
        raw_metadata,
        prepared,
    })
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

fn prepare_part_lifecycle(
    lc: BorrowedPartLifecycle<'_>,
    filter: Option<&SseStreamFilter>,
) -> Incoming {
    let wants_data = filter.is_none_or(SseStreamFilter::wants_part_lifecycle_data);
    let watched = filter.is_none_or(|f| f.is_watched(&lc.session_id));
    let (text_phase, raw_native, native_omitted) = match lc.raw_native {
        Some(raw) if wants_data || (watched && lc.kind.is_text()) => {
            let clean = crate::json::sanitize_str(raw);
            let phase = (watched && lc.kind.is_text())
                .then(|| serde_json::from_str::<WireNativePhase>(&clean).ok().and_then(|p| p.0))
                .flatten();
            let raw_native = wants_data.then(|| Arc::from(clean.as_ref()));
            (phase, raw_native, !wants_data)
        }
        Some(_) => (None, None, true),
        None => (None, None, false),
    };
    let (text, text_omitted) = if watched || wants_data {
        (lc.text.map(Cow::into_owned), false)
    } else {
        (None, lc.text.is_some())
    };
    Incoming::PartLifecycle(StreamPartLifecycle {
        kind: lc.kind,
        session_id: lc.session_id.into_owned(),
        assistant_message_id: lc.assistant_message_id.into_owned(),
        ordinal: lc.ordinal,
        part_id: lc.part_id.map(Cow::into_owned),
        text,
        text_omitted,
        native_omitted,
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

/// Read-only tool names mirroring `files::watch::READ_ONLY_TOOLS`; any other explicit tool name on
/// `session.tool.success` already triggers file-mutation invalidation without scanning `metadata`.
/// Keep in sync with `packages/desktop/features/files/src/watch.rs` (`READ_ONLY_TOOLS`).
const READ_ONLY_TOOLS: [&str; 10] = [
    "read",
    "glob",
    "grep",
    "list",
    "ls",
    "webfetch",
    "websearch",
    "todoread",
    "skill",
    "question",
];

fn wire_name_may_mutate(name: Option<&str>) -> bool {
    name.is_some_and(|n| !READ_ONLY_TOOLS.iter().any(|t| n.eq_ignore_ascii_case(t)))
}

#[derive(Default)]
struct WireMutatesMeta(bool);

crate::json::lenient::map_visitor!('de, WireMutatesMeta, WireMutatesMeta(false), |map| {
    let mut found = false;
    while let Some(k) = map.next_key::<crate::json::lenient::KeyStr<'de>>()? {
        if !found && &*k == "filediff" {
            let rv = map.next_value::<&'de serde_json::value::RawValue>()?;
            found = rv.get().trim_start().starts_with('{');
        } else if !found && &*k == "files" {
            let rv = map.next_value::<&'de serde_json::value::RawValue>()?;
            found = rv.get().trim_start().starts_with('[');
        } else {
            map.next_value::<serde::de::IgnoredAny>()?;
        }
    }
    Ok(WireMutatesMeta(found))
});

fn has_file_mutation_meta(raw_meta: &str) -> bool {
    if !raw_meta.contains("\"filediff\"")
        && !raw_meta.contains("\"files\"")
        && !raw_meta.contains("\\u")
    {
        return false;
    }
    let clean = crate::json::sanitize_str(raw_meta);
    serde_json::from_str::<WireMutatesMeta>(&clean).is_ok_and(|m| m.0)
}

/// Extracts the single scalar field read by `agent_rows::step_of` for a `session.tool.called`
/// frame on an unwatched session, draining all other keys via `IgnoredAny` with zero `ColdStr`
/// copy or compression.
/// Keep in sync with `packages/desktop/features/timeline-extras/src/agent_rows/mod.rs` (`step_of`).
fn scan_header_input(
    wire_name: Option<&str>,
    raw_input: Option<&str>,
) -> Option<(&'static str, Box<str>)> {
    let raw = raw_input?;
    let (primary, secondary): (&'static str, Option<&'static str>) = match wire_name? {
        "shell" | "bash" => ("description", Some("command")),
        "read" | "write" | "edit" => ("filePath", Some("path")),
        "grep" | "glob" => ("pattern", None),
        "task" | "subagent" => ("description", None),
        "webfetch" => ("url", None),
        "skill" => ("name", None),
        _ => return None,
    };
    if !raw.contains(primary)
        && !secondary.is_some_and(|s| raw.contains(s))
        && !raw.contains("\\u")
    {
        return None;
    }
    struct HeaderVisitor {
        primary: &'static str,
        secondary: Option<&'static str>,
    }
    impl<'de> serde::de::Visitor<'de> for HeaderVisitor {
        type Value = Option<(&'static str, Box<str>)>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a tool input object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut first: Option<Box<str>> = None;
            let mut second: Option<Box<str>> = None;
            while let Some(k) = map.next_key::<crate::json::lenient::KeyStr<'de>>()? {
                if &*k == self.primary {
                    first = map
                        .next_value::<crate::json::lenient::Atom<'de>>()?
                        .into_boxed_str();
                } else if self.secondary.is_some_and(|s| &*k == s) {
                    second = map
                        .next_value::<crate::json::lenient::Atom<'de>>()?
                        .into_boxed_str();
                } else {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            if let Some(v) = first {
                Ok(Some((self.primary, v)))
            } else if let (Some(sk), Some(v)) = (self.secondary, second) {
                Ok(Some((sk, v)))
            } else {
                Ok(None)
            }
        }
    }
    let clean = crate::json::sanitize_str(raw);
    let mut de = serde_json::Deserializer::from_str(&clean);
    serde::de::Deserializer::deserialize_map(&mut de, HeaderVisitor { primary, secondary })
        .ok()
        .flatten()
}

fn prepare_tool_event(
    te: BorrowedToolEvent<'_>,
    tool_names: &mut ToolNameCache,
    filter: Option<&SseStreamFilter>,
) -> Incoming {
    let wants_data = filter.is_none_or(SseStreamFilter::wants_tool_event_data);
    let watched = filter.is_none_or(|f| f.is_watched(&te.session_id));
    let wire_name = te.name.as_deref().map(Box::<str>::from);
    let raw_data = wants_data.then(|| {
        let clean_raw = crate::json::sanitize_str(te.raw_data);
        Arc::from(clean_raw.as_ref())
    });
    let (payload, mutates_files_meta, header_input) = if watched {
        let built = match te.kind {
            ToolEventKind::InputStarted => {
                let known = if let Some(n) = te.name.as_deref().filter(|s| !s.is_empty()) {
                    tool_names.insert(&te.session_id, &te.assistant_message_id, &te.id, n);
                    Some(n)
                } else {
                    tool_names.get(&te.session_id, &te.assistant_message_id, &te.id)
                };
                PreparedToolPayload::InputStarted(PreparedToolCalled::build(
                    wire_name.clone(),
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
                PreparedToolPayload::Called(PreparedToolCalled::build(
                    wire_name.clone(),
                    known,
                    te.raw_input,
                ))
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
                    wire_name.clone(),
                    known,
                    te.raw_metadata,
                    te.raw_content,
                    te.raw_error,
                ))
            }
        };
        let mutates =
            matches!(&built, PreparedToolPayload::Finished(f) if f.ok && f.mutates_files_meta);
        (Some(built), mutates, None)
    } else {
        if matches!(te.kind, ToolEventKind::Success | ToolEventKind::Failed) {
            tool_names.remove(&te.session_id, &te.assistant_message_id, &te.id);
        }
        let header_input = if te.kind == ToolEventKind::Called {
            scan_header_input(wire_name.as_deref(), te.raw_input)
        } else {
            None
        };
        let mutates = te.kind == ToolEventKind::Success
            && !wire_name_may_mutate(wire_name.as_deref())
            && te.raw_metadata.is_some_and(has_file_mutation_meta);
        (None, mutates, header_input)
    };
    let mutated_paths = if mutates_files_meta && te.kind == ToolEventKind::Success {
        te.raw_metadata.and_then(mutated_paths::scan)
    } else {
        None
    };
    Incoming::ToolEvent(Arc::new(PreparedToolEvent {
        kind: te.kind,
        session_id: te.session_id.into_owned(),
        assistant_message_id: te.assistant_message_id.into_owned(),
        id: te.id.into_owned(),
        wire_name,
        mutates_files_meta,
        mutated_paths,
        header_input,
        location: te.location.map(owned_location),
        hub_at_us: None,
        raw_data,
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
    filter: Option<&SseStreamFilter>,
) -> Result<Option<ParsedFrame<'a>>, WireError> {
    if let Some(borrowed) = try_parse_borrowed(payload) {
        return Ok(match borrowed {
            BorrowedEvent::Ignore => None,
            BorrowedEvent::Delta(delta) => Some(ParsedFrame::Delta(delta)),
            BorrowedEvent::StepStreamed(step) => Some(ParsedFrame::StepStreamed(step)),
            BorrowedEvent::PartLifecycle(lc) => {
                Some(ParsedFrame::Other(prepare_part_lifecycle(lc, filter)))
            }
            BorrowedEvent::UsageUpdated(usage) => {
                Some(ParsedFrame::Other(prepare_usage_updated(usage)))
            }
            BorrowedEvent::ToolProgress(tp) => {
                prepare_tool_progress(tp, tool_names, filter).map(ParsedFrame::Other)
            }
            BorrowedEvent::ToolEvent(te) => {
                Some(ParsedFrame::Other(prepare_tool_event(te, tool_names, filter)))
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
                ) && filter.is_none_or(|f| f.is_watched(sid))
                {
                    tool_names.insert(sid, mid, id, name);
                }
            }
            "session.tool.progress" => {
                if let Some(f) = filter
                    && !f.wants_tool_progress_meta()
                    && let Some(sid) = data["sessionID"].as_str()
                    && !f.is_watched(sid)
                {
                    return Ok(None);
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
    // The location an event is about (a branch change's folder, the location `location.shutdown`
    // evicted, a location-scoped catalog update).
    let location = v["location"].take();
    if !location.is_null() && (data.is_object() || data.is_null()) {
        data["eventLocation"] = location;
    }
    Ok(Some(Incoming::Event { ty, data }))
}