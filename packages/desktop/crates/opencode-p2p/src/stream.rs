//! Bidirectional `blood-p2p` stream implementing `std::io::Read + std::io::Write` plus discrete
//! frame I/O, half-close, timeout, cancellation, non-blocking reads, and readiness wake callbacks.

use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use polling::Poller;

use crate::endpoint::{ConnLifetime, DriverCmd};
use crate::error::{CloseReason, MAX_FRAME_BYTES, P2pError};

/// Maximum buffered outbound bytes per stream before writers backpressure.
const MAX_TX_QUEUE_BYTES: usize = 2 * 1024 * 1024;

/// Batch threshold for reporting consumed RX bytes back to `bp_ep_stream_credit`.
const RX_CREDIT_BATCH_BYTES: u64 = 32 * 1024;

/// Callback invoked when new RX bytes, EOF, or an error becomes readable on a [`P2pStream`].
pub type ReadinessWaker = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug)]
enum StreamFailure {
    Reset { stream_id: u16, code: u16 },
    ConnClosed { reason: CloseReason, retryable: bool },
}

impl StreamFailure {
    fn to_io_error(&self) -> io::Error {
        self.to_p2p_error().to_io_error()
    }

    fn to_p2p_error(&self) -> P2pError {
        match *self {
            Self::Reset { stream_id, code } => P2pError::StreamReset { stream_id, code },
            Self::ConnClosed { reason, retryable } => P2pError::Closed { reason, retryable },
        }
    }
}

struct StreamInner {
    rx_queue: VecDeque<Vec<u8>>,
    rx_offset: usize,
    pending_rx_credit: u64,
    remote_eof: bool,
    rx_error: Option<StreamFailure>,
    tx_queue: VecDeque<Vec<u8>>,
    tx_queued_bytes: usize,
    fin_pending: bool,
    fin_sent: bool,
    local_half_closed: bool,
    local_reset: bool,
    handle_dropped: bool,
    cancelled: bool,
    nonblocking: bool,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
    waker: Option<ReadinessWaker>,
}

impl StreamInner {
    fn new() -> Self {
        Self {
            rx_queue: VecDeque::new(),
            rx_offset: 0,
            pending_rx_credit: 0,
            remote_eof: false,
            rx_error: None,
            tx_queue: VecDeque::new(),
            tx_queued_bytes: 0,
            fin_pending: false,
            fin_sent: false,
            local_half_closed: false,
            local_reset: false,
            handle_dropped: false,
            cancelled: false,
            nonblocking: false,
            read_timeout: None,
            write_timeout: None,
            waker: None,
        }
    }

    fn is_readable(&self) -> bool {
        !self.rx_queue.is_empty() || self.remote_eof || self.rx_error.is_some() || self.cancelled
    }
}

pub(crate) struct StreamShared {
    inner: Mutex<StreamInner>,
    condvar: Condvar,
}

impl StreamShared {
    pub(crate) fn new() -> Self {
        Self { inner: Mutex::new(StreamInner::new()), condvar: Condvar::new() }
    }

    /// Buffers inbound `data` for the reader. Returns `true` when the handle was already dropped
    /// and our FIN has gone out, meaning the driver should reset and evict the stream so a peer
    /// that is still sending is released instead of blocking on a full RX window.
    pub(crate) fn push_rx(&self, data: &[u8]) -> bool {
        let waker = {
            let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if st.remote_eof || st.rx_error.is_some() || st.local_reset {
                return false;
            }
            if st.handle_dropped {
                if data.is_empty() {
                    return false;
                }
                if st.fin_sent {
                    st.local_reset = true;
                    return true;
                }
                // Defer returning credit until `mark_fin_sent` so queued TX + FIN go out first
                // without letting a peer stall permanently at a zero RX window afterward.
                st.pending_rx_credit = st.pending_rx_credit.saturating_add(data.len() as u64);
                return false;
            }
            if !data.is_empty() {
                st.rx_queue.push_back(data.to_vec());
            }
            self.condvar.notify_all();
            st.waker.clone()
        };
        if let Some(w) = waker {
            w();
        }
        false
    }

    /// Records that the driver submitted `ep_stream_close` (FIN). When the handle is already
    /// dropped and the remote is still open, returns any deferred RX credit to release so a peer
    /// already blocked on a full window can send again and trigger a stream reset.
    pub(crate) fn mark_fin_sent(&self) -> u64 {
        let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        st.fin_sent = true;
        if st.handle_dropped && !st.remote_eof && st.rx_error.is_none() && !st.local_reset {
            let credit = st.pending_rx_credit;
            st.pending_rx_credit = 0;
            return credit;
        }
        0
    }

    pub(crate) fn mark_remote_eof(&self) {
        let waker = {
            let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if st.remote_eof {
                return;
            }
            st.remote_eof = true;
            self.condvar.notify_all();
            st.waker.clone()
        };
        if let Some(w) = waker {
            w();
        }
    }

    pub(crate) fn mark_reset(&self, stream_id: u16, code: u16) {
        let waker = {
            let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            st.rx_error.get_or_insert(StreamFailure::Reset { stream_id, code });
            st.tx_queue.clear();
            st.tx_queued_bytes = 0;
            st.fin_pending = false;
            self.condvar.notify_all();
            st.waker.clone()
        };
        if let Some(w) = waker {
            w();
        }
    }

    pub(crate) fn mark_conn_closed(&self, reason: CloseReason, retryable: bool) {
        let waker = {
            let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            st.rx_error.get_or_insert(StreamFailure::ConnClosed { reason, retryable });
            st.tx_queue.clear();
            st.tx_queued_bytes = 0;
            st.fin_pending = false;
            self.condvar.notify_all();
            st.waker.clone()
        };
        if let Some(w) = waker {
            w();
        }
    }

    /// Pops the next queued outbound frame without removing it until `ack_tx_front` confirms
    /// `bp_conn_send` accepted it.
    pub(crate) fn peek_tx_front(&self) -> Option<Vec<u8>> {
        let st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        st.tx_queue.front().cloned()
    }

    /// Removes the front outbound frame after `bp_conn_send` returns `BP_OK` and returns whether
    /// a deferred FIN (`bp_conn_close_stream`) should now be sent. Fires the readiness waker when
    /// outbound queue space reopens below `MAX_TX_QUEUE_BYTES` so non-blocking writers recover
    /// immediately from `WouldBlock`.
    pub(crate) fn pop_tx_front(&self) -> bool {
        let (send_fin, waker) = {
            let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let mut wake = None;
            if let Some(frame) = st.tx_queue.pop_front() {
                let was_full = st.tx_queued_bytes >= MAX_TX_QUEUE_BYTES;
                st.tx_queued_bytes = st.tx_queued_bytes.saturating_sub(frame.len());
                self.condvar.notify_all();
                if st.tx_queue.is_empty() || (was_full && st.tx_queued_bytes < MAX_TX_QUEUE_BYTES) {
                    wake = st.waker.clone();
                }
            }
            let send_fin = if st.tx_queue.is_empty() && st.fin_pending {
                st.fin_pending = false;
                true
            } else {
                false
            };
            (send_fin, wake)
        };
        if let Some(w) = waker {
            w();
        }
        send_fin
    }

    pub(crate) fn has_tx_work(&self) -> bool {
        let st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        !st.tx_queue.is_empty() || st.fin_pending
    }

    pub(crate) fn is_evictable(&self) -> bool {
        let st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        st.handle_dropped
            && (st.local_reset
                || (st.tx_queue.is_empty()
                    && !st.fin_pending
                    && (st.remote_eof || st.rx_error.is_some())))
    }
}

/// Safe bidirectional stream over an authenticated `blood-p2p` connection.
///
/// Implements [`Read`] + [`Write`] (automatically chunking writes to `<= 65_497` B) as well as
/// discrete frame I/O (`read_frame` / `write_frame`), half-close, timeouts, non-blocking reads,
/// and readiness wake callbacks for event-loop integration (`sse_reactor`, PTY `SocketWait`).
pub struct P2pStream {
    conn_id: u64,
    stream_id: u16,
    shared: Arc<StreamShared>,
    cmd_tx: Sender<DriverCmd>,
    poller: Arc<Poller>,
    _conn_life: Arc<ConnLifetime>,
}

impl std::fmt::Debug for P2pStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("P2pStream")
            .field("conn_id", &self.conn_id)
            .field("stream_id", &self.stream_id)
            .finish()
    }
}

impl P2pStream {
    pub(crate) fn new(
        conn_id: u64,
        stream_id: u16,
        shared: Arc<StreamShared>,
        cmd_tx: Sender<DriverCmd>,
        poller: Arc<Poller>,
        conn_life: Arc<ConnLifetime>,
    ) -> Self {
        Self { conn_id, stream_id, shared, cmd_tx, poller, _conn_life: conn_life }
    }

    /// The `blood-p2p` stream ID on its parent connection.
    pub fn stream_id(&self) -> u16 {
        self.stream_id
    }

    /// Sets the blocking read timeout (`None` = wait indefinitely).
    pub fn set_read_timeout(&self, timeout: Option<Duration>) {
        let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        st.read_timeout = timeout;
    }

    /// Sets the blocking write timeout (`None` = wait indefinitely).
    pub fn set_write_timeout(&self, timeout: Option<Duration>) {
        let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        st.write_timeout = timeout;
    }

    /// Enables or disables non-blocking mode (`WouldBlock` instead of blocking on `read`/`write`).
    pub fn set_nonblocking(&self, nonblocking: bool) {
        let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        st.nonblocking = nonblocking;
        self.shared.condvar.notify_all();
    }

    /// Installs or clears a callback fired whenever RX data, EOF, or an error arrives.
    pub fn set_readiness_waker(&self, waker: Option<ReadinessWaker>) {
        let fire_now = {
            let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let readable = st.is_readable();
            st.waker = waker.clone();
            readable
        };
        if fire_now && let Some(w) = waker {
            w();
        }
    }

    /// True if a `read()` call will make immediate progress (buffered data, EOF, error, or cancel).
    pub fn has_readable(&self) -> bool {
        let st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        st.is_readable()
    }

    /// True while both directions are still usable (neither half-closed, EOF, reset, nor cancelled).
    pub fn is_open(&self) -> bool {
        let st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        !st.local_half_closed
            && !st.local_reset
            && !st.remote_eof
            && st.rx_error.is_none()
            && !st.cancelled
    }

    /// Cancels any blocked `read()` / `write()` calls immediately with `ErrorKind::Interrupted`.
    pub fn cancel(&self) {
        let waker = {
            let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
            st.cancelled = true;
            self.shared.condvar.notify_all();
            st.waker.clone()
        };
        if let Some(w) = waker {
            w();
        }
    }

    /// Half-closes the local send side (fencing any queued outbound frames before sending FIN).
    pub fn half_close(&self) {
        let send_now = {
            let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if st.local_half_closed || st.local_reset {
                return;
            }
            st.local_half_closed = true;
            if st.tx_queue.is_empty() {
                true
            } else {
                st.fin_pending = true;
                false
            }
        };
        if send_now {
            self.cmd_tx
                .send(DriverCmd::CloseStream {
                    conn_id: self.conn_id,
                    stream_id: self.stream_id,
                    evict: false,
                })
                .ok();
            self.poller.notify().ok();
        } else {
            self.cmd_tx.send(DriverCmd::FlushTx { conn_id: self.conn_id }).ok();
            self.poller.notify().ok();
        }
    }

    /// Abruptly resets the stream in both directions with `code`.
    pub fn reset(&self, code: u16) {
        let waker = {
            let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if st.local_reset {
                return;
            }
            st.local_reset = true;
            st.local_half_closed = true;
            st.rx_error.get_or_insert(StreamFailure::Reset { stream_id: self.stream_id, code });
            st.rx_queue.clear();
            st.rx_offset = 0;
            st.tx_queue.clear();
            st.tx_queued_bytes = 0;
            st.fin_pending = false;
            self.shared.condvar.notify_all();
            st.waker.clone()
        };
        if let Some(w) = waker {
            w();
        }
        self.cmd_tx
            .send(DriverCmd::ResetStream {
                conn_id: self.conn_id,
                stream_id: self.stream_id,
                code,
                evict: false,
            })
            .ok();
        self.poller.notify().ok();
    }

    /// Reads one discrete carrier frame (preserving frame boundaries for `opencode-pair-token/2`).
    /// Returns `Ok(None)` on clean remote EOF.
    pub fn read_frame(&self, timeout: Option<Duration>) -> Result<Option<Vec<u8>>, P2pError> {
        let deadline = timeout.map(|d| Instant::now() + d);
        let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(mut frame) = st.rx_queue.pop_front() {
                if st.rx_offset > 0 {
                    frame.drain(..st.rx_offset);
                    st.rx_offset = 0;
                }
                let credit = frame.len() as u64;
                drop(st);
                self.notify_rx_consumed(credit);
                return Ok(Some(frame));
            }
            if st.remote_eof {
                return Ok(None);
            }
            if let Some(err) = &st.rx_error {
                return Err(err.to_p2p_error());
            }
            if st.cancelled {
                return Err(P2pError::Io(io::Error::new(
                    ErrorKind::Interrupted,
                    "p2p stream cancelled",
                )));
            }
            match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return Err(P2pError::Timeout("p2p stream read_frame"));
                    }
                    let (guard, _) = self
                        .shared
                        .condvar
                        .wait_timeout(st, rem)
                        .unwrap_or_else(PoisonError::into_inner);
                    st = guard;
                }
                None => {
                    st = self.shared.condvar.wait(st).unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }

    /// Writes one discrete carrier frame (`data.len() <= MAX_FRAME_BYTES`).
    pub fn write_frame(&self, data: &[u8]) -> Result<(), P2pError> {
        if data.len() > MAX_FRAME_BYTES {
            return Err(P2pError::InvalidArgument(format!(
                "frame size {} exceeds MAX_FRAME_BYTES ({MAX_FRAME_BYTES})",
                data.len()
            )));
        }
        self.enqueue_frame(data, true).map_err(P2pError::Io)
    }

    fn notify_rx_consumed(&self, bytes: u64) {
        if bytes > 0 {
            self.cmd_tx
                .send(DriverCmd::RxConsumed {
                    conn_id: self.conn_id,
                    stream_id: self.stream_id,
                    bytes,
                })
                .ok();
            self.poller.notify().ok();
        }
    }

    fn enqueue_frame(&self, chunk: &[u8], wait_flushed: bool) -> io::Result<()> {
        let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let deadline = st.write_timeout.map(|d| Instant::now() + d);
        loop {
            if let Some(err) = &st.rx_error {
                return Err(err.to_io_error());
            }
            if st.local_half_closed || st.local_reset {
                return Err(io::Error::new(ErrorKind::BrokenPipe, "p2p stream write side closed"));
            }
            if st.cancelled {
                return Err(io::Error::new(ErrorKind::Interrupted, "p2p stream cancelled"));
            }
            if st.tx_queued_bytes < MAX_TX_QUEUE_BYTES || st.tx_queue.is_empty() {
                st.tx_queued_bytes = st.tx_queued_bytes.saturating_add(chunk.len());
                st.tx_queue.push_back(chunk.to_vec());
                break;
            }
            if st.nonblocking {
                return Err(ErrorKind::WouldBlock.into());
            }
            match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return Err(io::Error::new(ErrorKind::TimedOut, "p2p stream write timed out"));
                    }
                    let (guard, _) = self
                        .shared
                        .condvar
                        .wait_timeout(st, rem)
                        .unwrap_or_else(PoisonError::into_inner);
                    st = guard;
                }
                None => {
                    st = self.shared.condvar.wait(st).unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
        drop(st);
        self.cmd_tx.send(DriverCmd::FlushTx { conn_id: self.conn_id }).ok();
        self.poller.notify().ok();

        if wait_flushed {
            self.wait_tx_drained()?;
        }
        Ok(())
    }

    fn wait_tx_drained(&self) -> io::Result<()> {
        let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if st.nonblocking {
            if st.tx_queue.is_empty() {
                return Ok(());
            }
            if let Some(err) = &st.rx_error {
                return Err(err.to_io_error());
            }
            if st.cancelled {
                return Err(io::Error::new(ErrorKind::Interrupted, "p2p stream cancelled"));
            }
            return Err(ErrorKind::WouldBlock.into());
        }
        let deadline = st.write_timeout.map(|d| Instant::now() + d);
        while !st.tx_queue.is_empty() {
            if let Some(err) = &st.rx_error {
                return Err(err.to_io_error());
            }
            if st.cancelled {
                return Err(io::Error::new(ErrorKind::Interrupted, "p2p stream cancelled"));
            }
            match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return Err(io::Error::new(ErrorKind::TimedOut, "p2p stream flush timed out"));
                    }
                    let (guard, _) = self
                        .shared
                        .condvar
                        .wait_timeout(st, rem)
                        .unwrap_or_else(PoisonError::into_inner);
                    st = guard;
                }
                None => {
                    st = self.shared.condvar.wait(st).unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
        Ok(())
    }
}

impl Read for P2pStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let deadline = st.read_timeout.map(|d| Instant::now() + d);
        loop {
            if let Some(front) = st.rx_queue.front() {
                let front_len = front.len();
                let avail = front_len.saturating_sub(st.rx_offset);
                let take = avail.min(buf.len());
                buf[..take].copy_from_slice(&front[st.rx_offset..st.rx_offset + take]);
                st.rx_offset += take;
                if st.rx_offset >= front_len {
                    st.rx_queue.pop_front();
                    st.rx_offset = 0;
                }
                st.pending_rx_credit = st.pending_rx_credit.saturating_add(take as u64);
                let send_credit = if st.pending_rx_credit >= RX_CREDIT_BATCH_BYTES
                    || st.rx_queue.is_empty()
                {
                    let c = st.pending_rx_credit;
                    st.pending_rx_credit = 0;
                    c
                } else {
                    0
                };
                drop(st);
                if send_credit > 0 {
                    self.notify_rx_consumed(send_credit);
                }
                return Ok(take);
            }
            if st.remote_eof {
                return Ok(0);
            }
            if let Some(err) = &st.rx_error {
                return Err(err.to_io_error());
            }
            if st.cancelled {
                return Err(io::Error::new(ErrorKind::Interrupted, "p2p stream cancelled"));
            }
            if st.nonblocking {
                return Err(ErrorKind::WouldBlock.into());
            }
            match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return Err(io::Error::new(ErrorKind::TimedOut, "p2p stream read timed out"));
                    }
                    let (guard, _) = self
                        .shared
                        .condvar
                        .wait_timeout(st, rem)
                        .unwrap_or_else(PoisonError::into_inner);
                    st = guard;
                }
                None => {
                    st = self.shared.condvar.wait(st).unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }
}

impl Write for P2pStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let take = buf.len().min(MAX_FRAME_BYTES);
        self.enqueue_frame(&buf[..take], false)?;
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.wait_tx_drained()
    }
}

impl Drop for P2pStream {
    fn drop(&mut self) {
        enum DropAction {
            Reset,
            CloseNow,
            FlushTx,
            Evict,
            None,
        }
        let (action, release_credit) = {
            let mut st = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
            st.handle_dropped = true;
            st.waker = None;
            let unread: u64 = st
                .rx_queue
                .iter()
                .map(|chunk| chunk.len() as u64)
                .sum::<u64>()
                .saturating_sub(st.rx_offset as u64);
            st.rx_queue.clear();
            st.rx_offset = 0;
            let remote_open = !st.remote_eof && st.rx_error.is_none();
            let mut release_credit = 0u64;
            let action = if st.local_reset {
                DropAction::Evict
            } else if remote_open && !st.local_half_closed && st.tx_queue.is_empty() {
                // Abandoned while remote is still sending with no pending outbound frames (such as
                // a queued WS Close frame) or graceful half-close: reset both directions so the
                // peer stops transmitting and buffered RX/TX state is reclaimed immediately.
                st.local_reset = true;
                st.local_half_closed = true;
                st.tx_queue.clear();
                st.tx_queued_bytes = 0;
                st.fin_pending = false;
                self.shared.condvar.notify_all();
                DropAction::Reset
            } else if !st.local_half_closed {
                st.local_half_closed = true;
                if st.tx_queue.is_empty() {
                    DropAction::CloseNow
                } else {
                    if remote_open {
                        st.pending_rx_credit = st.pending_rx_credit.saturating_add(unread);
                    }
                    st.fin_pending = true;
                    DropAction::FlushTx
                }
            } else if !remote_open && st.tx_queue.is_empty() && !st.fin_pending {
                DropAction::Evict
            } else {
                // Keep tracked until remote EOF so further inbound data after FIN triggers a reset.
                if remote_open {
                    let total = st.pending_rx_credit.saturating_add(unread);
                    if st.fin_sent {
                        st.pending_rx_credit = 0;
                        release_credit = total;
                    } else {
                        st.pending_rx_credit = total;
                    }
                }
                DropAction::None
            };
            (action, release_credit)
        };
        if release_credit > 0 {
            self.notify_rx_consumed(release_credit);
        }
        match action {
            DropAction::Reset => {
                self.cmd_tx
                    .send(DriverCmd::ResetStream {
                        conn_id: self.conn_id,
                        stream_id: self.stream_id,
                        code: 0,
                        evict: true,
                    })
                    .ok();
                self.poller.notify().ok();
            }
            DropAction::CloseNow => {
                self.cmd_tx
                    .send(DriverCmd::CloseStream {
                        conn_id: self.conn_id,
                        stream_id: self.stream_id,
                        evict: true,
                    })
                    .ok();
                self.poller.notify().ok();
            }
            DropAction::FlushTx => {
                self.cmd_tx.send(DriverCmd::FlushTx { conn_id: self.conn_id }).ok();
                self.poller.notify().ok();
            }
            DropAction::Evict => {
                self.cmd_tx
                    .send(DriverCmd::EvictStream {
                        conn_id: self.conn_id,
                        stream_id: self.stream_id,
                    })
                    .ok();
                self.poller.notify().ok();
            }
            DropAction::None => {}
        }
    }
}