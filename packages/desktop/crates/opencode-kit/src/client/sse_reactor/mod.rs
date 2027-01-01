//! Native shared SSE reactor (`opencode-events-rune`): short-lived `2 s` HTTP/TLS `/api/event`
//! dials and reconnect timers run on Rune's shared task pool (`rune_core::task::{spawn,
//! spawn_after}`), while all open non-blocking SSE sockets multiplex onto ONE lazily-started
//! `1 MiB`-stack `polling::Poller` thread that exits cleanly when zero streams remain.

mod machines;
mod reads;
mod schedule;
mod teardown;

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use rune_core::time::Instant;

use self::machines::{
    ArmedInterest, ReadBudget, SseExit, SseIdle, SseIdleEvent, SseIdleStep, SseSocketEffect, SseSocketEvent, SseSocketState,
    TlsWriteState, step_sse_idle,
};
use self::reads::{SseGzipDecoder, drive_reads, flush_tls};
use self::schedule::{handle_failure, prune_waiters};
pub(super) use self::schedule::{start_epoch, start_events, wake_reconnects};
use self::teardown::{remove_closed, teardown_reactor_on_error};
use super::polled::{PolledSocket, SseReactorStream, SseTransport};
use super::sse::{ChunkState, ConnectedSse, ContentEncoding, FrameAccumulator, SseLineBuffer, down};
use super::streams;
use super::worker::StreamState;
use crate::wire_error::{WireKind, read_failure};

/// Stack size for the single shared `opencode-events-rune` poller thread (`1 MiB`).
const REACTOR_STACK_BYTES: usize = 1024 * 1024;
/// Scratch read buffer size (`16 KiB`, matching one full TLS 1.2/1.3 plaintext record).
const READ_BUF_BYTES: usize = 16 * 1024;
/// Reusable scratch buffer for incremental gzip inflation (`8 KiB`), bounding expansion per step so
/// `FRAME_LIMIT` and stop checks abort promptly on compressed bursts.
const INFLATE_BUF_BYTES: usize = 8 * 1024;
/// Maximum `read()` calls per socket per reactor turn before yielding to sibling sockets.
const MAX_READS_PER_TURN: usize = 32;
/// Floor below which a remaining wait clamps up to `1 ms` so millisecond OS waits never busy-spin.
const MIN_WAIT_SLICE: Duration = Duration::from_millis(1);

struct PendingAttach {
    connected: ConnectedSse,
    stream: Arc<streams::Stream>,
    epoch: u64,
    stream_state: StreamState,
    dial_wake_epoch: u64,
}

struct ActiveSse {
    sock: SseReactorStream,
    stream: Arc<streams::Stream>,
    epoch: u64,
    stream_state: StreamState,
    socket_state: SseSocketState,
    dial_wake_epoch: u64,
    leftover: Vec<u8>,
    chunk_state: ChunkState,
    gzip: Option<Box<SseGzipDecoder>>,
    line_buf: SseLineBuffer,
    accumulator: FrameAccumulator,
    tls_write: TlsWriteState,
    armed: ArmedInterest,
    read_budget: ReadBudget,
}

/// Explicit lifecycle state of the single process-wide `opencode-events-rune` reactor thread.
///
/// Strict lock order: `REACTOR` -> `Stream::track`, and `WAITERS` -> `Stream::track`.
/// `REACTOR` and `WAITERS` are never nested, and `Waker` callbacks always run with no locks held.
enum ReactorState {
    Stopped,
    Running { poller: Arc<polling::Poller>, incoming: VecDeque<PendingAttach> },
}

static REACTOR: OnceLock<Mutex<ReactorState>> = OnceLock::new();
static ACTIVE_REACTOR_BYTES: AtomicUsize = AtomicUsize::new(0);

fn lock_reactor() -> MutexGuard<'static, ReactorState> {
    REACTOR.get_or_init(|| Mutex::new(ReactorState::Stopped)).lock().unwrap_or_else(PoisonError::into_inner)
}

#[inline]
fn hashbrown_table_bytes<K, V>(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    let raw = cap.saturating_mul(8).saturating_add(6).saturating_div(7).max(4);
    let buckets = raw.checked_next_power_of_two().unwrap_or(raw);
    buckets.saturating_mul(size_of::<(K, V)>().saturating_add(1)).saturating_add(16)
}

fn pending_queue_bytes(queue: &VecDeque<PendingAttach>) -> usize {
    queue.iter().fold(
        queue.capacity().saturating_mul(size_of::<PendingAttach>()),
        |acc, item| acc.saturating_add(item.connected.leftover.capacity()),
    )
}

fn publish_reactor_bytes(
    guard: &ReactorGuard,
    read_buf_cap: usize,
    inflate_buf_cap: usize,
    to_remove_cap: usize,
    ready_events_cap: usize,
) {
    let conns_bytes = guard.conns.values().fold(
        hashbrown_table_bytes::<usize, ActiveSse>(guard.conns.capacity()),
        |acc, conn| {
            let gzip_bytes = conn.gzip.as_deref().map_or(0, SseGzipDecoder::estimated_bytes);
            acc.saturating_add(conn.leftover.capacity())
                .saturating_add(gzip_bytes)
                .saturating_add(conn.line_buf.estimated_bytes())
                .saturating_add(conn.accumulator.estimated_bytes())
        },
    );
    let total = read_buf_cap
        .saturating_add(inflate_buf_cap)
        .saturating_add(conns_bytes)
        .saturating_add(pending_queue_bytes(&guard.pending_attach))
        .saturating_add(to_remove_cap.saturating_mul(size_of::<(usize, SseExit)>()))
        .saturating_add(ready_events_cap.saturating_mul(size_of::<(usize, bool, bool)>()));
    ACTIVE_REACTOR_BYTES.store(total, Ordering::Relaxed);
}

/// Non-blocking approximate heap bytes retained by the shared SSE reactor's active stream framing
/// buffers (`read_buf`, per-stream `leftover`/`SseLineBuffer`/`FrameAccumulator`) and pending
/// attach queues (disjoint from `net_trust::estimated_pool_bytes`).
pub(in crate::client) fn estimated_bytes() -> usize {
    let incoming_bytes = REACTOR.get().and_then(|lock| lock.try_lock().ok()).map_or(0, |state| {
        match &*state {
            ReactorState::Running { incoming, .. } => pending_queue_bytes(incoming),
            ReactorState::Stopped => 0,
        }
    });
    incoming_bytes.saturating_add(ACTIVE_REACTOR_BYTES.load(Ordering::Relaxed))
}

/// Unwind-safe guard for `opencode-events-rune`: if `poller.wait` fails or a callback panics,
/// resets `REACTOR` to `Stopped`, deregisters/closes every active, pending, and stranded socket
/// FD first, and reschedules live streams without risking double-panic aborts while unwinding.
struct ReactorGuard {
    conns: HashMap<usize, ActiveSse>,
    pending_attach: VecDeque<PendingAttach>,
    active: bool,
}

impl Drop for ReactorGuard {
    fn drop(&mut self) {
        if self.active {
            ACTIVE_REACTOR_BYTES.store(0, Ordering::Relaxed);
            teardown_reactor_on_error(&mut self.conns, &mut self.pending_attach);
            rune_core::task::idle();
        }
    }
}

/// Wakes `opencode-events-rune` and prunes superseded/closed retry timers so closed hubs and
/// replaced `streams::verify` epochs deregister and close their FDs immediately.
pub(super) fn on_stream_closed() {
    prune_waiters();
    let poller = {
        let state = lock_reactor();
        match &*state {
            ReactorState::Running { poller, .. } => Some(Arc::clone(poller)),
            ReactorState::Stopped => None,
        }
    };
    if let Some(poller) = poller {
        poller.notify().ok();
    }
}

pub(super) fn attach_to_reactor(
    connected: ConnectedSse,
    stream: Arc<streams::Stream>,
    epoch: u64,
    stream_state: StreamState,
    dial_wake_epoch: u64,
) {
    let item = PendingAttach { connected, stream, epoch, stream_state, dial_wake_epoch };
    let mut guard = lock_reactor();
    if !item.stream.live(item.epoch) { drop(guard); drop(item); return; }
    match &mut *guard {
        ReactorState::Running { poller, incoming } => {
            incoming.push_back(item);
            let notify = Arc::clone(poller);
            drop(guard);
            notify.notify().ok();
        }
        ReactorState::Stopped => {
            let Ok(poller) = polling::Poller::new() else {
                drop(guard);
                let PendingAttach { connected, stream, epoch, stream_state, dial_wake_epoch } = item;
                drop(connected);
                handle_failure(stream, epoch, stream_state, down(WireKind::Other("failed to create SSE poller".into())), dial_wake_epoch);
                return;
            };
            let poller = Arc::new(poller);
            let thread_poller = Arc::clone(&poller);
            let spawned = std::thread::Builder::new()
                .name("opencode-events-rune".to_owned())
                .stack_size(REACTOR_STACK_BYTES)
                .spawn(move || run_reactor(thread_poller));
            if let Err(err) = spawned {
                drop(guard);
                let PendingAttach { connected, stream, epoch, stream_state, dial_wake_epoch } = item;
                drop(connected);
                handle_failure(stream, epoch, stream_state, down(WireKind::Other(format!("failed to spawn opencode-events-rune: {err}"))), dial_wake_epoch);
                return;
            }
            let mut incoming = VecDeque::with_capacity(4);
            incoming.push_back(item);
            *guard = ReactorState::Running { poller, incoming };
            drop(guard);
        }
    }
}

fn run_reactor(poller: Arc<polling::Poller>) {
    crate::tag_thread("desktop.server_sse");
    let mut guard = ReactorGuard { conns: HashMap::new(), pending_attach: VecDeque::new(), active: true };
    let mut next_key: usize = 1;
    let mut events = std::num::NonZeroUsize::new(64).map_or_else(polling::Events::new, polling::Events::with_capacity);
    let mut idle = SseIdle::Clean { last: None };
    let mut to_remove: Vec<(usize, SseExit)> = Vec::new();
    let mut ready_events: Vec<(usize, bool, bool)> = Vec::new();
    let mut read_buf = vec![0u8; READ_BUF_BYTES];
    let mut inflate_buf: Vec<u8> = Vec::new();
    let mut dirty_bytes = true;

    loop {
        {
            let mut state = lock_reactor();
            match &mut *state {
                ReactorState::Running { incoming, .. }
                    if incoming.is_empty() && guard.pending_attach.is_empty() && guard.conns.is_empty() =>
                {
                    *state = ReactorState::Stopped;
                    guard.active = false;
                    ACTIVE_REACTOR_BYTES.store(0, Ordering::Relaxed);
                    drop(state);
                    rune_core::task::idle();
                    return;
                }
                ReactorState::Running { incoming, .. } => guard.pending_attach.extend(incoming.drain(..)),
                ReactorState::Stopped => {
                    guard.active = false;
                    ACTIVE_REACTOR_BYTES.store(0, Ordering::Relaxed);
                    drop(state);
                    rune_core::task::idle();
                    return;
                }
            }
        }

        while let Some(pending) = guard.pending_attach.pop_front() {
            dirty_bytes = true;
            let _ = step_sse_idle(&mut idle, SseIdleEvent::Worked);
            if !pending.stream.live(pending.epoch) { continue; }
            // `polling` reserves `usize::MAX` as its internal `NOTIFY_KEY`.
            while next_key == usize::MAX || guard.conns.contains_key(&next_key) {
                next_key = next_key.wrapping_add(1);
            }
            let key = next_key;
            next_key = next_key.wrapping_add(1);
            let ConnectedSse { transport, leftover, chunk_state, encoding, handshake_deadline } = pending.connected;
            let attached = match transport {
                SseTransport::Tcp(tcp) => {
                    PolledSocket::add(Arc::clone(&poller), tcp, polling::Event::readable(key))
                        .map(SseReactorStream::Polled)
                        .map_err(|(t, e)| {
                            drop(t);
                            e
                        })
                }
                SseTransport::P2p(p2p_stream) => {
                    let notify_poller = Arc::clone(&poller);
                    p2p_stream.set_readiness_waker(Some(Arc::new(move || {
                        notify_poller.notify().ok();
                    })));
                    Ok(SseReactorStream::P2p(p2p_stream))
                }
            };
            match attached {
                Ok(sock) => {
                    let gzip = match encoding {
                        ContentEncoding::Identity => None,
                        ContentEncoding::Gzip => {
                            if inflate_buf.is_empty() {
                                inflate_buf.resize(INFLATE_BUF_BYTES, 0);
                            }
                            Some(Box::new(SseGzipDecoder::new()))
                        }
                    };
                    guard.conns.insert(key, ActiveSse {
                        sock,
                        stream: pending.stream,
                        epoch: pending.epoch,
                        stream_state: pending.stream_state,
                        socket_state: SseSocketState::AwaitingConnected { deadline: handshake_deadline },
                        dial_wake_epoch: pending.dial_wake_epoch,
                        leftover,
                        chunk_state,
                        gzip,
                        line_buf: SseLineBuffer::new(),
                        accumulator: FrameAccumulator::new(),
                        tls_write: TlsWriteState::Idle,
                        armed: ArmedInterest::Readable,
                        // Probe immediately so body bytes piggybacked onto the header read or TLS
                        // record (`server.connected`) deliver without waiting for an OS edge.
                        read_budget: ReadBudget::Continue,
                    });
                }
                Err(err) => {
                    handle_failure(pending.stream, pending.epoch, pending.stream_state, down(read_failure(err)), pending.dial_wake_epoch);
                }
            }
        }

        for (key, readable, writable) in ready_events.drain(..) {
            let Some(conn) = guard.conns.get_mut(&key) else { continue };
            conn.armed = ArmedInterest::Disarmed;
            if !conn.stream.live(conn.epoch) {
                to_remove.push((key, SseExit::Closed));
                continue;
            }
            if writable && conn.tls_write == TlsWriteState::WantWrite {
                let _ = step_sse_idle(&mut idle, SseIdleEvent::Worked);
                if let Err(err) = flush_tls(conn) {
                    to_remove.push((key, SseExit::Failed(err)));
                    continue;
                }
                if conn.sock.is_tls() {
                    // Flushing TLS records may unblock buffered inbound plaintext.
                    conn.read_budget = ReadBudget::Continue;
                }
            }
            if readable || !writable {
                conn.read_budget = ReadBudget::Continue;
            }
        }
        if !to_remove.is_empty() {
            dirty_bytes = true;
            remove_closed(&mut guard.conns, &mut to_remove, &mut idle);
        }

        let sweep_now = Instant::now();
        for (&key, conn) in &mut guard.conns {
            if !conn.stream.live(conn.epoch) {
                to_remove.push((key, SseExit::Closed));
                continue;
            }
            if conn.sock.p2p_has_readable() {
                conn.read_budget = ReadBudget::Continue;
            }
            let mut worked = false;
            if conn.read_budget == ReadBudget::Continue {
                let (did_work, exit) = drive_reads(conn, &mut read_buf, &mut inflate_buf);
                worked = did_work;
                if worked { let _ = step_sse_idle(&mut idle, SseIdleEvent::Worked); }
                if let Some(exit) = exit {
                    to_remove.push((key, exit));
                    continue;
                }
            }
            let check_now = if worked { Instant::now() } else { sweep_now };
            if conn.socket_state.step(SseSocketEvent::Tick { now: check_now }) == SseSocketEffect::TimedOut {
                to_remove.push((key, SseExit::Failed(down(WireKind::TimedOut))));
            }
        }
        if !to_remove.is_empty() {
            dirty_bytes = true;
            remove_closed(&mut guard.conns, &mut to_remove, &mut idle);
        }
        if guard.conns.is_empty() {
            if dirty_bytes {
                publish_reactor_bytes(&guard, read_buf.capacity(), inflate_buf.capacity(), to_remove.capacity(), ready_events.capacity());
                dirty_bytes = false;
            }
            continue;
        }

        for (&key, conn) in &mut guard.conns {
            if conn.sock.is_p2p() {
                continue;
            }
            let wanted = match conn.tls_write {
                TlsWriteState::Idle => ArmedInterest::Readable,
                TlsWriteState::WantWrite => ArmedInterest::ReadWrite,
            };
            if conn.armed != wanted {
                let ev = match wanted {
                    ArmedInterest::Readable => polling::Event::readable(key),
                    ArmedInterest::ReadWrite => polling::Event::all(key),
                    ArmedInterest::Disarmed => unreachable!(),
                };
                if let Err(err) = conn.sock.modify(ev) {
                    to_remove.push((key, SseExit::Failed(down(read_failure(err)))));
                } else {
                    conn.armed = wanted;
                }
            }
        }
        if !to_remove.is_empty() {
            dirty_bytes = true;
            remove_closed(&mut guard.conns, &mut to_remove, &mut idle);
            if guard.conns.is_empty() {
                publish_reactor_bytes(&guard, read_buf.capacity(), inflate_buf.capacity(), to_remove.capacity(), ready_events.capacity());
                dirty_bytes = false;
                continue;
            }
        }

        // Always poll so sibling sockets never starve when one socket hits `MAX_READS_PER_TURN`;
        // use a zero timeout when any socket still has buffered reads to continue immediately.
        let timeout = if guard.conns.values().any(|c| c.read_budget == ReadBudget::Continue) {
            Some(Duration::ZERO)
        } else {
            let now = Instant::now();
            let socket_wait = guard
                .conns
                .values()
                .map(|c| c.socket_state.deadline())
                .min()
                .map(|d| d.saturating_duration_since(now).max(MIN_WAIT_SLICE));
            match step_sse_idle(&mut idle, SseIdleEvent::Quiet { now }) {
                SseIdleStep::Collect => {
                    for conn in guard.conns.values_mut() {
                        conn.line_buf.shrink_idle();
                        conn.accumulator.shrink_idle();
                        if let Some(gzip) = conn.gzip.as_deref_mut() {
                            gzip.shrink_idle();
                        }
                    }
                    publish_reactor_bytes(&guard, read_buf.capacity(), inflate_buf.capacity(), to_remove.capacity(), ready_events.capacity());
                    dirty_bytes = false;
                    rune_core::task::idle();
                    continue;
                }
                SseIdleStep::Wait(rem) => {
                    let idle_wait = rem.max(MIN_WAIT_SLICE);
                    Some(socket_wait.map_or(idle_wait, |sw| sw.min(idle_wait)))
                }
                SseIdleStep::Park => socket_wait,
            }
        };

        if dirty_bytes {
            publish_reactor_bytes(&guard, read_buf.capacity(), inflate_buf.capacity(), to_remove.capacity(), ready_events.capacity());
            dirty_bytes = false;
        }
        events.clear();
        match poller.wait(&mut events, timeout) {
            Ok(_) => {
                for ev in events.iter() { ready_events.push((ev.key, ev.readable, ev.writable)); }
            }
            Err(ref err) if err.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}
