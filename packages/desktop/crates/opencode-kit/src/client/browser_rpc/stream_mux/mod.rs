//! Desktop-side multiplexed binary WebSocket stream client with fair round-robin scheduling,
//! bounded per-stream and per-attachment credit flow control, half-close FIN, immediate RESET
//! cancellation, heartbeats, and clean detach teardown
//! (`packages/plugin-browser/src/stream-mux.ts`, opencode#66217).

mod stream;
mod worker;

use std::collections::{BTreeMap, VecDeque, btree_map::Entry};
use std::net::TcpStream;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tungstenite::WebSocket;
use tungstenite::stream::MaybeTlsStream;

use super::http::{AbortHandle, AbortWaitLease};
use super::stream_wire::{
    DEFAULT_CLIENT_STREAM_WINDOW_BYTES, FRAME_DATA_CHUNK_BYTES, MAX_ATTACHMENT_BUFFERED_BYTES,
    MAX_PENDING_CONNECTS_PER_ATTACHMENT, MAX_STREAMS_PER_ATTACHMENT, MAX_WS_BUFFERED_BYTES,
    Frame, ResetCode, encode_frame,
};
use super::types::{CLOSE_ATTACHMENT_REPLACED, MuxCloseInfo, TunnelTarget, setup_failed};
pub use stream::{MuxStream, ReadOutcome};

const DEFAULT_CLOSE_REASON: &str = "Browser tunnel disconnected.";

#[derive(Clone, Copy, Debug)]
pub struct MuxConfig {
    pub stream_window_bytes: u32,
    pub credit_batch_bytes: u32,
    pub frame_chunk_bytes: usize,
    pub max_ws_buffered_bytes: usize,
    pub max_streams: usize,
    pub max_pending_connects: usize,
    pub max_attachment_buffered_bytes: usize,
    pub stream_outbound_high_water_bytes: usize,
    pub stream_outbound_low_water_bytes: usize,
    pub heartbeat_interval: Duration,
    pub heartbeat_timeout: Duration,
}

impl Default for MuxConfig {
    fn default() -> Self {
        let stream_window_bytes = DEFAULT_CLIENT_STREAM_WINDOW_BYTES;
        let credit_batch_bytes = (256 * 1024).min(stream_window_bytes / 4).max(1);
        let stream_outbound_high_water_bytes = (256 * 1024).min(stream_window_bytes as usize);
        Self {
            stream_window_bytes,
            credit_batch_bytes,
            frame_chunk_bytes: FRAME_DATA_CHUNK_BYTES,
            max_ws_buffered_bytes: MAX_WS_BUFFERED_BYTES,
            max_streams: MAX_STREAMS_PER_ATTACHMENT,
            max_pending_connects: MAX_PENDING_CONNECTS_PER_ATTACHMENT,
            max_attachment_buffered_bytes: MAX_ATTACHMENT_BUFFERED_BYTES,
            stream_outbound_high_water_bytes,
            stream_outbound_low_water_bytes: (stream_outbound_high_water_bytes / 2).max(FRAME_DATA_CHUNK_BYTES),
            heartbeat_interval: Duration::from_secs(25),
            heartbeat_timeout: Duration::from_secs(60),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StreamStatus {
    Opening,
    Open,
    Closed,
}

/// Explicit outbound half-close (`FIN`) lifecycle for one multiplexed stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OutboundFin {
    None,
    Pending,
    Sent,
}

/// Explicit teardown lifecycle for one [`ClientMux`] connection.
pub(super) enum MuxLifecycle {
    Open,
    Closing { code: u16, reason: String, send_goaway: bool },
    Closed { reason: String },
}

pub(super) struct ClientStreamState {
    pub status: StreamStatus,
    pub send_window: u32,
    pub recv_window: u32,
    pub consumed_since_credit: u32,
    pub inbound_chunks: VecDeque<Vec<u8>>,
    pub inbound_offset: usize,
    pub inbound_bytes: usize,
    pub inbound_fin_received: bool,
    pub outbound_chunks: VecDeque<Vec<u8>>,
    pub outbound_offset: usize,
    pub outbound_bytes: usize,
    pub outbound_fin: OutboundFin,
    pub in_round_robin: bool,
    pub error: Option<String>,
}

impl ClientStreamState {
    pub(super) fn has_writable_output(&self) -> bool {
        if self.status != StreamStatus::Open {
            return false;
        }
        (self.outbound_bytes > 0 && self.send_window > 0)
            || (self.outbound_bytes == 0 && self.outbound_fin == OutboundFin::Pending)
    }

    pub(super) fn clear_closed(&mut self) {
        self.status = StreamStatus::Closed;
        self.outbound_chunks.clear();
        self.outbound_offset = 0;
        self.outbound_bytes = 0;
        self.inbound_chunks.clear();
        self.inbound_offset = 0;
        self.inbound_bytes = 0;
        self.in_round_robin = false;
    }
}

pub(super) struct MuxState {
    pub cfg: MuxConfig,
    pub lifecycle: MuxLifecycle,
    pub next_stream_id: u32,
    pub attachment_bytes: usize,
    pub pending_connects: usize,
    pub streams: BTreeMap<u32, ClientStreamState>,
    pub control_queue: VecDeque<Vec<u8>>,
    pub round_robin: VecDeque<u32>,
}

impl MuxState {
    pub(super) fn is_closed(&self) -> bool {
        matches!(self.lifecycle, MuxLifecycle::Closed { .. })
    }

    pub(super) fn is_closing(&self) -> bool {
        matches!(self.lifecycle, MuxLifecycle::Closing { .. })
    }

    pub(super) fn close_reason(&self) -> String {
        match &self.lifecycle {
            MuxLifecycle::Closed { reason } => reason.clone(),
            MuxLifecycle::Open | MuxLifecycle::Closing { .. } => DEFAULT_CLOSE_REASON.to_owned(),
        }
    }

    pub(super) fn take_pending_close(&mut self) -> Option<(u16, String, bool)> {
        if !self.is_closing() {
            return None;
        }
        match std::mem::replace(&mut self.lifecycle, MuxLifecycle::Open) {
            MuxLifecycle::Closing { code, reason, send_goaway } => Some((code, reason, send_goaway)),
            _ => unreachable!(),
        }
    }

    pub(super) fn reserve_bytes(&mut self, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        if self.attachment_bytes.saturating_add(bytes) > self.cfg.max_attachment_buffered_bytes {
            return false;
        }
        self.attachment_bytes += bytes;
        true
    }

    pub(super) fn release_bytes(&mut self, bytes: usize) {
        self.attachment_bytes = self.attachment_bytes.saturating_sub(bytes);
    }

    pub(super) fn enqueue_control(&mut self, frame: &Frame) {
        if self.is_closed() {
            return;
        }
        if let Ok(bytes) = encode_frame(frame) {
            self.control_queue.push_back(bytes);
        }
    }

    pub(super) fn mark_writable(&mut self, id: u32) {
        if self.is_closed() {
            return;
        }
        if let Some(s) = self.streams.get_mut(&id)
            && !s.in_round_robin
            && s.has_writable_output()
        {
            s.in_round_robin = true;
            self.round_robin.push_back(id);
        }
    }

    pub(super) fn cleanup_stream(
        &mut self,
        id: u32,
        error: Option<String>,
        send_reset: Option<(ResetCode, String)>,
    ) {
        let Some(mut s) = self.streams.remove(&id) else {
            return;
        };
        if s.status == StreamStatus::Opening {
            self.pending_connects = self.pending_connects.saturating_sub(1);
        }
        let to_release = s.outbound_bytes.saturating_add(s.inbound_bytes);
        self.release_bytes(to_release);
        s.clear_closed();
        s.error = error;
        if let Some((code, reason)) = send_reset
            && !self.is_closed()
        {
            self.enqueue_control(&Frame::Reset { stream_id: id, code, reason });
        }
        if s.error.is_some() {
            self.streams.insert(id, s);
        }
    }

    pub(super) fn maybe_finish_stream(&mut self, id: u32) {
        if let Some(s) = self.streams.get_mut(&id)
            && s.status == StreamStatus::Open
            && s.inbound_fin_received
            && s.inbound_bytes == 0
            && s.outbound_fin == OutboundFin::Sent
        {
            s.status = StreamStatus::Closed;
        }
    }

    pub(super) fn pop_next_data_frame(&mut self) -> Option<Vec<u8>> {
        while let Some(id) = self.round_robin.pop_front() {
            let Some(s) = self.streams.get_mut(&id) else {
                continue;
            };
            s.in_round_robin = false;
            if s.status != StreamStatus::Open {
                continue;
            }
            if s.outbound_bytes > 0 && s.send_window > 0 {
                let max_take = self.cfg.frame_chunk_bytes.min(s.send_window as usize);
                let chunk = take_chunk(&mut s.outbound_chunks, &mut s.outbound_offset, max_take);
                let len = chunk.len();
                s.outbound_bytes = s.outbound_bytes.saturating_sub(len);
                s.send_window = s.send_window.saturating_sub(len as u32);
                if s.has_writable_output() {
                    s.in_round_robin = true;
                    self.round_robin.push_back(id);
                }
                self.release_bytes(len);
                return encode_frame(&Frame::Data { stream_id: id, data: chunk }).ok();
            }
            if s.outbound_bytes == 0 && s.outbound_fin == OutboundFin::Pending {
                s.outbound_fin = OutboundFin::Sent;
                self.maybe_finish_stream(id);
                return encode_frame(&Frame::Fin { stream_id: id }).ok();
            }
        }
        None
    }

    pub(super) fn finish_shutdown(&mut self, code: u16, reason: String) -> Option<MuxCloseInfo> {
        if self.is_closed() {
            return None;
        }
        let final_reason = if reason.is_empty() { DEFAULT_CLOSE_REASON.to_owned() } else { reason.clone() };
        self.lifecycle = MuxLifecycle::Closed { reason: final_reason.clone() };
        self.control_queue.clear();
        self.round_robin.clear();
        self.pending_connects = 0;
        self.attachment_bytes = 0;
        for s in self.streams.values_mut() {
            s.clear_closed();
            if s.error.is_none() {
                s.error = Some(final_reason.clone());
            }
        }
        Some(MuxCloseInfo {
            code,
            replaced: code == CLOSE_ATTACHMENT_REPLACED || reason == "replaced",
            reason: final_reason,
        })
    }
}

/// Client-side binary WebSocket multiplexer owning one prewarmed connection.
pub struct ClientMux {
    pub(super) state: Mutex<MuxState>,
    pub(super) cv: Condvar,
    pub(super) poller: Arc<polling::Poller>,
}

impl ClientMux {
    pub(super) fn lock(&self) -> MutexGuard<'_, MuxState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers an abort waiter that synchronizes on `self.state` before notifying `self.cv`,
    /// preventing lost wakeups when callers park on `self.cv` without a polling slice.
    pub(super) fn abort_waiter(self: &Arc<Self>, abort: &AbortHandle) -> Option<AbortWaitLease> {
        let weak = Arc::downgrade(self);
        abort.register_waiter(move || {
            if let Some(mux) = weak.upgrade() {
                drop(mux.lock());
                mux.cv.notify_all();
            }
        })
    }

    /// Spawns the dedicated `browser-stream-mux` I/O worker thread for `ws`.
    pub fn spawn(
        ws: WebSocket<MaybeTlsStream<TcpStream>>,
        cfg: MuxConfig,
        on_closed: Box<dyn FnOnce(MuxCloseInfo) + Send + 'static>,
    ) -> Result<Arc<Self>, String> {
        let poller = Arc::new(
            polling::Poller::new().map_err(|e| setup_failed("create stream mux poller", &e))?,
        );
        let mux = Arc::new(Self {
            state: Mutex::new(MuxState {
                cfg,
                lifecycle: MuxLifecycle::Open,
                next_stream_id: 1,
                attachment_bytes: 0,
                pending_connects: 0,
                streams: BTreeMap::new(),
                control_queue: VecDeque::new(),
                round_robin: VecDeque::new(),
            }),
            cv: Condvar::new(),
            poller,
        });
        let mux_thread = mux.clone();
        std::thread::Builder::new()
            .name("browser-stream-mux".into())
            .spawn(move || worker::run_mux_loop(mux_thread, ws, on_closed))
            .map_err(|e| setup_failed("spawn browser stream mux thread", &e))?;
        Ok(mux)
    }

    pub fn is_closed(&self) -> bool {
        self.lock().is_closed()
    }

    pub fn ping(&self) {
        let mut token = [0u8; 8];
        getrandom::fill(&mut token).ok();
        let mut g = self.lock();
        if g.is_closed() {
            return;
        }
        g.enqueue_control(&Frame::Ping { token });
        drop(g);
        self.poller.notify().ok();
    }

    /// Requests clean detach closure: sends best-effort `GOAWAY` + WS close, settles every
    /// pending opener / reader / credit-starved writer with a cancellation error.
    pub fn close(&self, code: u16, reason: &str) {
        let mut g = self.lock();
        if matches!(g.lifecycle, MuxLifecycle::Open) {
            g.lifecycle = MuxLifecycle::Closing { code, reason: reason.to_owned(), send_goaway: true };
        }
        drop(g);
        self.poller.notify().ok();
    }

    /// Opens one multiplexed TCP stream to `target` on the remote server.
    pub fn open_stream(
        self: &Arc<Self>,
        target: &TunnelTarget,
        abort: &AbortHandle,
    ) -> Result<MuxStream, String> {
        if abort.is_aborted() {
            return Err("Browser tunnel open was cancelled.".into());
        }
        let id = {
            let mut g = self.lock();
            if g.is_closed() {
                return Err(g.close_reason());
            }
            let live_count = g.streams.values().filter(|s| s.status != StreamStatus::Closed).count();
            if live_count >= g.cfg.max_streams || g.pending_connects >= g.cfg.max_pending_connects {
                return Err(format!(
                    "Browser attachment has reached its {}-stream limit.",
                    g.cfg.max_streams
                ));
            }
            let initial_window = g.cfg.stream_window_bytes;
            let state = ClientStreamState {
                status: StreamStatus::Opening,
                send_window: 0,
                recv_window: initial_window,
                consumed_since_credit: 0,
                inbound_chunks: VecDeque::new(),
                inbound_offset: 0,
                inbound_bytes: 0,
                inbound_fin_received: false,
                outbound_chunks: VecDeque::new(),
                outbound_offset: 0,
                outbound_bytes: 0,
                outbound_fin: OutboundFin::None,
                in_round_robin: false,
                error: None,
            };
            let mut candidate = g.next_stream_id;
            g.next_stream_id = if candidate >= 0xffff_fffe { 1 } else { candidate + 1 };
            if let Entry::Vacant(v) = g.streams.entry(candidate) {
                v.insert(state);
            } else if let Some(id_free) = (1..=0xffff_fffe).find(|k| !g.streams.contains_key(k)) {
                candidate = id_free;
                g.streams.insert(candidate, state);
            } else {
                return Err("Browser stream ID space exhausted.".into());
            }
            g.pending_connects += 1;
            g.enqueue_control(&Frame::Open {
                stream_id: candidate,
                host: target.host.clone(),
                port: target.port,
                initial_window,
            });
            candidate
        };
        self.poller.notify().ok();

        let mut abort_lease = None;
        let mut g = self.lock();
        loop {
            if abort.is_aborted() {
                if let Some(status) = g.streams.get(&id).map(|s| s.status) {
                    let send_reset =
                        (status != StreamStatus::Closed).then(|| (ResetCode::Cancelled, String::new()));
                    g.cleanup_stream(
                        id,
                        Some("Browser tunnel open was cancelled.".into()),
                        send_reset,
                    );
                    g.streams.remove(&id);
                    drop(g);
                    self.cv.notify_all();
                    self.poller.notify().ok();
                }
                return Err("Browser tunnel open was cancelled.".into());
            }
            match g.streams.get(&id) {
                Some(s) if s.status == StreamStatus::Open => {
                    return Ok(MuxStream::new(self.clone(), id));
                }
                Some(s) if s.status == StreamStatus::Closed => {
                    let err = s
                        .error
                        .clone()
                        .unwrap_or_else(|| "Browser tunnel stream closed while opening.".into());
                    g.streams.remove(&id);
                    return Err(err);
                }
                None => {
                    return Err(if g.is_closed() {
                        g.close_reason()
                    } else {
                        "Browser tunnel stream closed while opening.".into()
                    });
                }
                Some(_) => {
                    if abort_lease.is_none() {
                        let Some(lease) = self.abort_waiter(abort) else { continue };
                        abort_lease = Some(lease);
                    }
                    g = self.cv.wait(g).unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }
}

fn take_chunk(chunks: &mut VecDeque<Vec<u8>>, offset: &mut usize, max_bytes: usize) -> Vec<u8> {
    let Some(head) = chunks.front() else {
        return Vec::new();
    };
    let available = head.len().saturating_sub(*offset);
    if available <= max_bytes {
        let front = chunks.pop_front().unwrap_or_default();
        let start = *offset;
        *offset = 0;
        if start == 0 { front } else { front[start..].to_vec() }
    } else {
        let start = *offset;
        let slice = head[start..start + max_bytes].to_vec();
        *offset = start + max_bytes;
        slice
    }
}
