//! SSE framing and native `/api/event` stream reader.
//!
//! Accumulates multi-line `data:` fields until a blank line (`\n\n` boundary), treats malformed
//! JSON as a stream error triggering reconnect/resync (`packages/client/src/promise/generated/client.ts:503-518`),
//! and enforces the 2 s `CONNECT_TIMEOUT` handshake deadline from request start until
//! `server.connected` arrives (`packages/client/src/solid/connection.ts:32,81-109`).

#[cfg(not(target_arch = "wasm32"))]
use std::io::{BufRead, BufReader, Read};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

/// Explicit state machine throttling idle thread-heap collection on the `opencode-events` stream
/// reader: active delta streams (including oversized line shrinks) only mark the heap dirty, while
/// quiet intervals (such as the server's 15 s `server.heartbeat`) and post-drop stream teardown
/// drain retained pages.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamHeap {
    Clean,
    Dirty { last_event: Instant },
}

#[cfg(not(target_arch = "wasm32"))]
enum StreamHeapEvent {
    Activity(Instant),
    Quiet(Instant),
}

#[cfg(not(target_arch = "wasm32"))]
fn step_stream_heap(state: &mut StreamHeap, event: StreamHeapEvent) -> bool {
    const IDLE_COLLECT_DELAY: Duration = Duration::from_secs(2);
    match (*state, event) {
        (_, StreamHeapEvent::Activity(now)) => {
            *state = StreamHeap::Dirty { last_event: now };
            false
        }
        (StreamHeap::Dirty { last_event }, StreamHeapEvent::Quiet(now))
            if now.duration_since(last_event) >= IDLE_COLLECT_DELAY =>
        {
            *state = StreamHeap::Clean;
            true
        }
        (StreamHeap::Clean | StreamHeap::Dirty { .. }, StreamHeapEvent::Quiet(_)) => false,
    }
}

/// Drains `opencode-events`'s thread heap when the stream exits, declared before `resp`, `reader`,
/// `line`, and `accumulator` so those buffers drop before `rune_core::task::idle()` runs.
#[cfg(not(target_arch = "wasm32"))]
struct StreamHeapGuard(std::cell::Cell<bool>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for StreamHeapGuard {
    fn drop(&mut self) {
        if self.0.get() {
            rune_core::task::idle();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
use rune_core::time::Instant;
#[cfg(not(target_arch = "wasm32"))]
use ureq::unversioned::transport::Connector;
use serde_json::Value;

use super::Incoming;
#[cfg(not(target_arch = "wasm32"))]
use super::{Server, http, streams, worker};
use crate::wire_error::{WireError, WireKind};

/// Maximum buffered size for one SSE line or assembled multi-line `data:` event payload.
pub(super) const FRAME_LIMIT: usize = 32 << 20;

/// Explicit SSE event-block accumulator (`packages/client/src/promise/generated/client.ts:503-518`):
/// collects `data:` lines until a blank line (`\n\n` boundary), joins them with `\n`, and fails
/// the stream on malformed JSON or oversized payloads so reconnect/resync runs.
pub(super) enum FrameAccumulator {
    /// No `data:` lines buffered in the current SSE event block.
    Idle,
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
        Self::Idle
    }

    pub(super) fn step(&mut self, line: &str) -> FrameOutcome {
        if line.is_empty() {
            let Self::Collecting { data } = std::mem::replace(self, Self::Idle) else {
                return FrameOutcome::None;
            };
            return match parse_payload(&data) {
                Ok(Some(event)) => FrameOutcome::Event(event),
                Ok(None) => FrameOutcome::None,
                Err(err) => FrameOutcome::Error(err),
            };
        }
        let Some(rest) = line.strip_prefix("data:") else {
            return FrameOutcome::None;
        };
        // WHATWG EventSource: strip at most one leading ASCII space after `data:`.
        let value = rest.strip_prefix(' ').unwrap_or(rest);
        match self {
            Self::Idle => {
                if value.len() > FRAME_LIMIT {
                    return FrameOutcome::Error(too_large());
                }
                *self = Self::Collecting { data: value.to_owned() };
            }
            Self::Collecting { data } => {
                if data.len().saturating_add(1).saturating_add(value.len()) > FRAME_LIMIT {
                    *self = Self::Idle;
                    return FrameOutcome::Error(too_large());
                }
                data.push('\n');
                data.push_str(value);
            }
        }
        FrameOutcome::None
    }
}

fn too_large() -> WireError {
    WireError::new("GET", "/api/event", WireKind::TooLarge { limit: FRAME_LIMIT as u64, length: None })
}

/// Parses one complete SSE JSON payload (`packages/client/src/promise/generated/client.ts:503-518`).
/// Invalid JSON returns a stream error so the worker reconnects and resyncs; empty `type` and
/// `server.heartbeat` return `Ok(None)`.
fn parse_payload(payload: &str) -> Result<Option<Incoming>, WireError> {
    let mut v = crate::json::from_str::<Value>(payload)
        .map_err(|e| WireError::new("GET", "/api/event", WireKind::Dropped(format!("invalid JSON in event stream: {e}"))))?;
    let ty = v["type"].as_str().unwrap_or("").to_owned();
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

/// Pre-handshake deadline gate shared with [`HandshakeTransport`]: clamps all pre-handshake
/// transport reads to `deadline` so `: heartbeat` comments or stalled streams never extend the
/// 2 s `CONNECT_TIMEOUT` window (`packages/client/src/solid/connection.ts:32,81-109`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
enum HandshakeGate {
    /// Awaiting `server.connected`; clamp I/O timeouts to remaining budget before `deadline`.
    Awaiting { deadline: Instant },
    /// `server.connected` arrived; reads use normal `stream.idle`.
    Open,
}

#[cfg(not(target_arch = "wasm32"))]
impl HandshakeGate {
    fn clamp(self, mut timeout: ureq::unversioned::transport::NextTimeout) -> Result<ureq::unversioned::transport::NextTimeout, ureq::Error> {
        let Self::Awaiting { deadline } = self else {
            return Ok(timeout);
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ureq::Error::Timeout(ureq::Timeout::Connect));
        }
        let cap = ureq::unversioned::transport::time::Duration::Exact(remaining);
        if cap < timeout.after {
            timeout.after = cap;
            timeout.reason = ureq::Timeout::Connect;
        }
        if timeout.per_read.is_none_or(|p| cap < p) {
            timeout.per_read = Some(cap);
        }
        if timeout.per_write.is_none_or(|p| cap < p) {
            timeout.per_write = Some(cap);
        }
        Ok(timeout)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct HandshakeConnector {
    inner: net_trust::AgentConnector,
    gate: Arc<Mutex<HandshakeGate>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Connector<()> for HandshakeConnector {
    type Out = HandshakeTransport;

    fn connect(
        &self,
        details: &ureq::unversioned::transport::ConnectionDetails,
        chained: Option<()>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(inner) = Connector::connect(&self.inner, details, chained)? else {
            return Ok(None);
        };
        Ok(Some(HandshakeTransport { inner, gate: Arc::clone(&self.gate) }))
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct HandshakeTransport {
    inner: Box<dyn ureq::unversioned::transport::Transport>,
    gate: Arc<Mutex<HandshakeGate>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ureq::unversioned::transport::Transport for HandshakeTransport {
    fn buffers(&mut self) -> &mut dyn ureq::unversioned::transport::Buffers {
        self.inner.buffers()
    }

    fn transmit_output(
        &mut self,
        amount: usize,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<(), ureq::Error> {
        let gate = *self.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.inner.transmit_output(amount, gate.clamp(timeout)?)
    }

    fn await_input(
        &mut self,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<bool, ureq::Error> {
        let gate = *self.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.inner.await_input(gate.clamp(timeout)?)
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Server {
    /// Reads `stream` as `epoch` (`packages/client/src/solid/connection.ts:32,81-109`): 2 s total
    /// handshake deadline from request start until `server.connected` arrives, then `stream.idle`
    /// (45 s) per-read timeout.
    pub(super) fn events(&self, stream: &streams::Stream, epoch: u64, state: &mut worker::StreamState) -> Result<(), WireError> {
        use crate::wire_error::{read_failure, transport};
        use worker::{Handshake, StreamEffect, StreamEvent, StreamState, stream_step};

        let down = |kind: WireKind| WireError::new("GET", "/api/event", kind);
        let handshake_deadline = Instant::now() + worker::CONNECT_TIMEOUT;
        let gate = Arc::new(Mutex::new(HandshakeGate::Awaiting { deadline: handshake_deadline }));
        let config = net_trust::agent_config_for(&self.base)
            .timeout_resolve(Some(worker::CONNECT_TIMEOUT))
            .timeout_connect(Some(worker::CONNECT_TIMEOUT))
            .timeout_recv_response(Some(worker::CONNECT_TIMEOUT))
            .timeout_per_read(Some(stream.idle))
            .http_status_as_error(false)
            .max_redirects(0);
        let built = if http::loopback(&self.base) { config.proxy(None).build() } else { config.build() };
        let inner = net_trust::connector_for(&built);
        let agent = ureq::Agent::with_parts(
            built,
            HandshakeConnector { inner, gate: Arc::clone(&gate) },
            ureq::unversioned::resolver::DefaultResolver::default(),
        );
        let mut req = agent.get(format!("{}/api/event", self.base)).header("Accept", "text/event-stream");
        if let Some(a) = &self.auth {
            req = req.header("Authorization", a);
        }
        let heap_guard = StreamHeapGuard(std::cell::Cell::new(false));
        let mut resp = req.call().map_err(|e| down(transport(e)))?;
        let content_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
        if resp.status().as_u16() != 200 {
            let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_owned);
            let body = resp.body_mut().with_config().limit(64 << 10).read_to_vec().unwrap_or_default();
            let answer = http::Answer { status: resp.status().as_u16(), content_type, location, body, first_byte: Instant::now() };
            return Err(answer.json("GET", "/api/event").err().unwrap_or_else(|| down(WireKind::Shape("an empty answer".into()))));
        }
        if !content_type.trim_start().to_ascii_lowercase().starts_with("text/event-stream") {
            return Err(down(WireKind::NotOpenCode { status: 200, what: http::kind_of(&content_type, false) }));
        }
        let mut reader = BufReader::new(resp.into_body().into_reader());
        let mut line = String::new();
        let mut accumulator = FrameAccumulator::new();
        let mut heap = StreamHeap::Clean;
        let limit = FRAME_LIMIT as u64;
        loop {
            if !stream.live(epoch) {
                stream_step(state, StreamEvent::Closed);
                return Ok(());
            }
            if !matches!(state, StreamState::Open { .. }) && Instant::now() >= handshake_deadline {
                return Err(down(WireKind::TimedOut));
            }
            const LINE_SHRINK_TRIGGER: usize = 64 * 1024;
            const LINE_SHRINK_FLOOR: usize = 8 * 1024;
            let shrink = line.len() <= LINE_SHRINK_FLOOR && line.capacity() > LINE_SHRINK_TRIGGER;
            line.clear();
            if shrink {
                line.shrink_to(LINE_SHRINK_FLOOR);
                let _ = step_stream_heap(&mut heap, StreamHeapEvent::Activity(Instant::now()));
                heap_guard.0.set(true);
            }
            let read = match (&mut reader).take(limit + 1).read_line(&mut line) {
                Ok(n) => n,
                Err(e) => {
                    if !stream.live(epoch) {
                        stream_step(state, StreamEvent::Closed);
                        return Ok(());
                    }
                    return Err(down(read_failure(e)));
                }
            };
            // Re-check epoch immediately after `read_line` unblocks so a superseded thread never
            // pollutes `last_heard` or delivers stale frames into `stream_step`.
            if !stream.live(epoch) {
                stream_step(state, StreamEvent::Closed);
                return Ok(());
            }
            if read == 0 {
                break;
            }
            if read as u64 > limit {
                heap_guard.0.set(true);
                return Err(down(WireKind::TooLarge { limit, length: None }));
            }
            stream.heard();
            let event = match accumulator.step(line.trim_end_matches(['\r', '\n'])) {
                FrameOutcome::None => {
                    let now = Instant::now();
                    if !matches!(state, StreamState::Open { .. }) && now >= handshake_deadline {
                        return Err(down(WireKind::TimedOut));
                    }
                    if matches!(accumulator, FrameAccumulator::Idle)
                        && step_stream_heap(&mut heap, StreamHeapEvent::Quiet(now))
                    {
                        if line.capacity() > LINE_SHRINK_FLOOR {
                            line.clear();
                            line.shrink_to(LINE_SHRINK_FLOOR);
                        }
                        heap_guard.0.set(false);
                        rune_core::task::idle();
                    }
                    continue;
                }
                FrameOutcome::Event(event) => {
                    let _ = step_stream_heap(&mut heap, StreamHeapEvent::Activity(Instant::now()));
                    heap_guard.0.set(true);
                    event
                }
                FrameOutcome::Error(err) => {
                    heap_guard.0.set(true);
                    return Err(err);
                }
            };
            let connected = matches!(&event, Incoming::Event { ty, .. } if ty == "server.connected");
            let mut pending_frame = Some(event);
            let mut delivered = false;
            for effect in stream_step(state, StreamEvent::Frame { connected, now: Instant::now() }) {
                match effect {
                    StreamEffect::DeliverHandshake(h) => {
                        *gate.lock().unwrap_or_else(|e| e.into_inner()) = HandshakeGate::Open;
                        let msg = match h {
                            Handshake::Opened => Incoming::Opened,
                            Handshake::Reconnected => Incoming::Reconnected,
                        };
                        if stream.inbox.send(msg).is_err() {
                            stream_step(state, StreamEvent::Closed);
                            return Ok(());
                        }
                        delivered = true;
                    }
                    StreamEffect::DeliverFrame => {
                        if let Some(msg) = pending_frame.take() {
                            if stream.inbox.send(msg).is_err() {
                                stream_step(state, StreamEvent::Closed);
                                return Ok(());
                            }
                            delivered = true;
                        }
                    }
                    StreamEffect::RejectHandshake(err) => return Err(err),
                    _ => {}
                }
            }
            if delivered {
                (stream.wake)();
            }
        }
        Err(down(WireKind::Dropped("the stream ended".into())))
    }
}
