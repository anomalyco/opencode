//! SSE event-block framing, HTTP/1.1 transfer decoding, and native `/api/event` connect handshake.
//!
//! Accumulates multi-line `data:` fields until a blank line (`\n\n` boundary), treats malformed
//! JSON as a stream error triggering reconnect/resync (`packages/client/src/promise/generated/client.ts:503-518`),
//! and enforces the 2 s `CONNECT_TIMEOUT` handshake deadline from request start until
//! `server.connected` arrives (`packages/client/src/solid/connection.ts:32,81-109`).

use serde_json::Value;

use super::Incoming;
use crate::wire_error::{WireError, WireKind};

#[cfg(not(target_arch = "wasm32"))]
mod dial;
#[cfg(not(target_arch = "wasm32"))]
mod framing;

#[cfg(not(target_arch = "wasm32"))]
pub(super) use dial::{ConnectedSse, dial_sse};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use framing::{ChunkState, ChunkStep, SseLineBuffer, down};

/// Maximum buffered size for one SSE line or assembled multi-line `data:` event payload.
pub(super) const FRAME_LIMIT: usize = 32 << 20;

/// Capacity above which an idle line/frame buffer shrinks back down to [`LINE_SHRINK_FLOOR`].
const LINE_SHRINK_TRIGGER: usize = 64 * 1024;
/// Retained floor after shrinking an oversized line/frame buffer (`8 KiB` hysteresis).
const LINE_SHRINK_FLOOR: usize = 8 * 1024;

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

    pub(super) fn step(&mut self, line: &str) -> FrameOutcome {
        if line.is_empty() {
            let prev = std::mem::replace(self, Self::Idle { buf: String::new() });
            let Self::Collecting { mut data } = prev else {
                *self = prev;
                return FrameOutcome::None;
            };
            let outcome = match parse_payload(&data) {
                Ok(Some(event)) => FrameOutcome::Event(event),
                Ok(None) => FrameOutcome::None,
                Err(err) => FrameOutcome::Error(err),
            };
            data.clear();
            if data.capacity() > LINE_SHRINK_TRIGGER {
                data.shrink_to(LINE_SHRINK_FLOOR);
            }
            *self = Self::Idle { buf: data };
            return outcome;
        }
        let Some(rest) = line.strip_prefix("data:") else {
            return FrameOutcome::None;
        };
        // WHATWG EventSource: strip at most one leading ASCII space after `data:`.
        let value = rest.strip_prefix(' ').unwrap_or(rest);
        match std::mem::replace(self, Self::Idle { buf: String::new() }) {
            Self::Idle { mut buf } => {
                if value.len() > FRAME_LIMIT {
                    shrink_buf(&mut buf);
                    *self = Self::Idle { buf };
                    return FrameOutcome::Error(too_large());
                }
                buf.clear();
                buf.push_str(value);
                *self = Self::Collecting { data: buf };
            }
            Self::Collecting { mut data } => {
                if data.len().saturating_add(1).saturating_add(value.len()) > FRAME_LIMIT {
                    shrink_buf(&mut data);
                    *self = Self::Idle { buf: data };
                    return FrameOutcome::Error(too_large());
                }
                data.push('\n');
                data.push_str(value);
                *self = Self::Collecting { data };
            }
        }
        FrameOutcome::None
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

/// Parses one complete SSE JSON payload (`packages/client/src/promise/generated/client.ts:503-518`).
/// Invalid JSON returns a stream error so the worker reconnects and resyncs; empty `type` and
/// `server.heartbeat` return `Ok(None)`.
fn parse_payload(payload: &str) -> Result<Option<Incoming>, WireError> {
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
