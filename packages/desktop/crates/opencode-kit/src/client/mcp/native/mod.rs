//! Native client MCP WebSocket transport: serial initial-dial dispatch, short-lived handshake
//! dials, and reconnect timers on Rune's shared task pool (`rune_core::task::{queue, spawn,
//! spawn_after}`), multiplexing all `Conn::Open` non-blocking WebSockets onto one lazily-started
//! shared `opencode-mcp-rune` `polling::Poller` thread that exits cleanly when zero open
//! connections remain.

mod dial;
mod io;
mod machines;
pub(super) mod raw;
mod retire;

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SendError, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rune_core::Waker;
use rune_core::task::Queue;
use rustc_hash::FxHashMap;
use tungstenite::Message;

use self::dial::{ConnectOutcome, RawWebSocket, close_raw_gracefully, dial, send_normal_close};
use self::io::{drive_reads, flush_conn};
use self::machines::{
    ArmedInterest, ConnExit, McpIdle, McpIdleEvent, McpIdleStep, ReadBudget, ReadyState, WriteState, mark_worked,
    step_mcp_idle,
};
use self::retire::{check_outbox, remove_closed, teardown_reactor_on_error};
use super::{CallSink, ClientMcpOptions, Conn, Outbound, Outbox, Shared, lock, transition, transition_no_wake};
use crate::client::Server;
use crate::client::ClientWebSocket;
use crate::client::polled::{McpReactorWebSocket, PolledSocket};

/// Wake handle stored in [`Outbox`] so outbound replies, tool-list updates, and `ClientMcp::close`
/// mark a specific connection pending and wake the shared `polling::Poller` without taking locks.
#[derive(Clone)]
pub(super) struct ReactorWake {
    poller: Arc<polling::Poller>,
    pending: Arc<AtomicBool>,
}

impl ReactorWake {
    pub(super) fn notify(&self) {
        self.pending.store(true, Ordering::Release);
        self.poller.notify().ok();
    }
}

struct ConnContext {
    server: Server,
    url: String,
    options: ClientMcpOptions,
    calls: CallSink,
    waker: Waker,
    shared: Arc<Shared>,
    delay: Duration,
}

impl ConnContext {
    fn is_closed(&self) -> bool { lock(&self.shared.state).conn.closed() }
}

struct PendingAttach {
    ws: Box<RawWebSocket>,
    ctx: ConnContext,
    out: Outbox,
    out_rx: Receiver<Outbound>,
    pending: Arc<AtomicBool>,
}

struct ActiveConn {
    ws: McpReactorWebSocket,
    ctx: ConnContext,
    out: Outbox,
    out_rx: Receiver<Outbound>,
    outbox_pending: Arc<AtomicBool>,
    in_flight: usize,
    ready: ReadyState,
    pending_writes: VecDeque<Message>,
    write_state: WriteState,
    armed: ArmedInterest,
    read_budget: ReadBudget,
}

/// Explicit lifecycle state of the single process-wide `opencode-mcp-rune` reactor thread.
/// Lock order is always `REACTOR` -> `Shared::state` (never the reverse), and `Waker` callbacks
/// are always invoked after dropping `REACTOR`.
enum ReactorState {
    Stopped,
    Running { poller: Arc<polling::Poller>, incoming: VecDeque<PendingAttach> },
}

static REACTOR: OnceLock<Mutex<ReactorState>> = OnceLock::new();

fn reactor_mutex() -> &'static Mutex<ReactorState> {
    REACTOR.get_or_init(|| Mutex::new(ReactorState::Stopped))
}

/// Unwind-safe guard for the shared reactor thread: if `poller.wait` fails or a callback panics,
/// resets `REACTOR` to `Stopped` and closes or reschedules every active and queued connection.
struct ReactorGuard {
    conns: FxHashMap<usize, ActiveConn>,
    active: bool,
}

impl Drop for ReactorGuard {
    fn drop(&mut self) {
        if self.active {
            teardown_reactor_on_error(&mut self.conns);
            rune_core::task::idle();
        }
    }
}

/// Shared serial queue for dispatching initial MCP dials off the UI thread.
/// Borrows a warm worker from Rune's shared task pool only while draining (zero dedicated idle OS
/// threads at rest, avoiding the per-30 s dedicated-thread respawn on the UI thread whenever a
/// pool worker is idle; the pool may still spawn a worker if all workers are busy or after its
/// 60 s full-app idle hibernation), while each handshake still runs on its own `opencode-mcp-dial`
/// task so slow remote dials never head-of-line block local sidecar dials.
fn dial_dispatcher() -> &'static Queue<ConnContext> {
    static DIAL_DISPATCHER: OnceLock<Queue<ConnContext>> = OnceLock::new();
    DIAL_DISPATCHER.get_or_init(|| {
        rune_core::task::queue("opencode-mcp-dial-dispatch", |ctx: ConnContext| {
            if !ctx.is_closed() {
                spawn_dial_task(ctx, None);
            }
            ControlFlow::Continue(())
        })
    })
}

fn dispatch_initial_dial(ctx: ConnContext) {
    if let Err(SendError(ctx)) = dial_dispatcher().send(ctx)
        && !ctx.is_closed()
    {
        spawn_dial_task(ctx, None);
    }
}

/// Starts a native client MCP connection by dispatching its initial handshake dial off the UI
/// thread; once connected, the socket joins the single shared `opencode-mcp-rune` poller thread.
pub(super) fn start(server: Server, options: ClientMcpOptions, calls: CallSink, waker: Waker, shared: Arc<Shared>) {
    let ctx = ConnContext {
        url: server.client_mcp_url(&options.directory, &options.name),
        delay: options.reconnect_min,
        server, options, calls, waker, shared,
    };
    if !ctx.is_closed() {
        dispatch_initial_dial(ctx);
    }
}

fn spawn_dial_task(ctx: ConnContext, after: Option<Duration>) {
    let (shared, waker) = (ctx.shared.clone(), ctx.waker.clone());
    let failed = match after {
        None => rune_core::task::spawn("opencode-mcp-dial", move || dial_once(ctx)).is_err(),
        Some(wait) => rune_core::task::spawn_after("opencode-mcp-dial", wait, move || dial_once(ctx)).is_err(),
    };
    if failed {
        lock(&shared.state).conn = Conn::Closed;
        waker();
    }
}

fn schedule_retry(ctx: ConnContext) {
    let wait = ctx.delay;
    let next = wait.saturating_mul(2).min(ctx.options.reconnect_max);
    schedule_backoff(ctx, wait, false, next);
}

fn schedule_backoff(ctx: ConnContext, wait: Duration, unsupported: bool, next_delay: Duration) {
    if transition(&ctx.shared, |_| Some(Conn::Waiting { unsupported }), &ctx.waker) {
        schedule_waiting(ctx, wait, next_delay);
    }
}

fn schedule_waiting(mut ctx: ConnContext, wait: Duration, next_delay: Duration) {
    ctx.delay = next_delay;
    spawn_dial_task(ctx, Some(wait));
}

fn dial_once(ctx: ConnContext) {
    if !transition(&ctx.shared, |_| Some(Conn::Dialing), &ctx.waker) { return; }
    let outcome = dial(&ctx.server, &ctx.url);
    if ctx.is_closed() {
        if let ConnectOutcome::Connected(mut ws) = outcome { send_normal_close(&mut ws); }
        return;
    }
    match outcome {
        ConnectOutcome::Connected(mut ws) => {
            ws.set_read_timeout(None).ok();
            ws.set_write_timeout(None).ok();
            if ws.set_nonblocking(true).is_err() {
                send_normal_close(&mut ws);
                schedule_retry(ctx);
                return;
            }
            attach_to_reactor(ws, ctx);
        }
        ConnectOutcome::Unsupported => {
            let (retry, keep_delay) = (ctx.options.unsupported_retry, ctx.delay);
            schedule_backoff(ctx, retry, true, keep_delay);
        }
        ConnectOutcome::LocationNotFound => {
            lock(&ctx.shared.state).conn = Conn::Closed;
            (ctx.waker)();
        }
        ConnectOutcome::Failed => schedule_retry(ctx),
    }
}

/// Transitions `ctx.shared` to `Conn::Open` wired to `poller` without invoking `waker` while
/// holding `REACTOR`; returns `Err(ws)` when already closed.
fn prepare_attach(
    poller: &Arc<polling::Poller>,
    ws: Box<RawWebSocket>,
    ctx: ConnContext,
) -> Result<(PendingAttach, Option<Waker>), Box<RawWebSocket>> {
    let (tx, out_rx) = channel::<Outbound>();
    let pending = Arc::new(AtomicBool::new(false));
    let out = Outbox { tx, wake: ReactorWake { poller: poller.clone(), pending: pending.clone() } };
    let open = out.clone();
    let Some(changed) = transition_no_wake(&ctx.shared, move |_| Some(Conn::Open { out: open, ready: None, list_changed: true })) else {
        return Err(ws);
    };
    let wake = changed.then(|| ctx.waker.clone());
    Ok((PendingAttach { ws, ctx, out, out_rx, pending }, wake))
}

fn attach_to_reactor(ws: Box<RawWebSocket>, ctx: ConnContext) {
    enum Action {
        Notify(Option<Arc<polling::Poller>>, Option<Waker>),
        Close(Box<RawWebSocket>, Option<ConnContext>),
    }
    let action = {
        let mut state = lock(reactor_mutex());
        match &mut *state {
            ReactorState::Running { poller, incoming } => match prepare_attach(poller, ws, ctx) {
                Ok((item, wake)) => { incoming.push_back(item); Action::Notify(Some(poller.clone()), wake) }
                Err(ws) => Action::Close(ws, None),
            },
            ReactorState::Stopped if ctx.is_closed() => Action::Close(ws, None),
            ReactorState::Stopped => match polling::Poller::new().map(Arc::new) {
                Err(_) => Action::Close(ws, Some(ctx)),
                Ok(poller) => match prepare_attach(&poller, ws, ctx) {
                    Err(ws) => Action::Close(ws, None),
                    Ok((item, wake)) => {
                        let tp = poller.clone();
                        if std::thread::Builder::new().name("opencode-mcp-rune".to_owned()).spawn(move || run_reactor(tp)).is_ok() {
                            *state = ReactorState::Running { poller, incoming: VecDeque::from([item]) };
                            Action::Notify(None, wake)
                        } else {
                            Action::Close(item.ws, Some(item.ctx))
                        }
                    }
                },
            },
        }
    };
    match action {
        Action::Notify(notify, wake) => {
            if let Some(p) = notify { p.notify().ok(); }
            if let Some(w) = wake { w(); }
        }
        Action::Close(mut ws, retry) => {
            send_normal_close(&mut ws);
            if let Some(ctx) = retry { schedule_retry(ctx); }
        }
    }
}

fn run_reactor(poller: Arc<polling::Poller>) {
    let mut guard = ReactorGuard { conns: FxHashMap::default(), active: true };
    let mut next_key: usize = 1;
    let mut events = std::num::NonZeroUsize::new(64).map_or_else(polling::Events::new, polling::Events::with_capacity);
    let mut idle = McpIdle::Clean { last: None };
    let mut to_remove: Vec<(usize, ConnExit)> = Vec::new();
    let mut ready_events: Vec<(usize, bool, bool)> = Vec::new();

    loop {
        let attached: Vec<PendingAttach> = {
            let mut state = lock(reactor_mutex());
            match &mut *state {
                ReactorState::Running { incoming, .. } if !incoming.is_empty() || !guard.conns.is_empty() => {
                    incoming.drain(..).collect()
                }
                other => {
                    *other = ReactorState::Stopped;
                    guard.active = false;
                    drop(state);
                    rune_core::task::idle();
                    return;
                }
            }
        };

        for pending in attached {
            mark_worked(&mut idle);
            if pending.ctx.is_closed() {
                close_raw_gracefully(*pending.ws);
                continue;
            }
            // `polling` reserves `usize::MAX` as its internal `NOTIFY_KEY`.
            while next_key == usize::MAX || guard.conns.contains_key(&next_key) {
                next_key = next_key.wrapping_add(1);
            }
            let key = next_key;
            next_key = next_key.wrapping_add(1);
            let attached = match *pending.ws {
                ClientWebSocket::Tcp(raw) => {
                    PolledSocket::add(poller.clone(), *raw, polling::Event::readable(key))
                        .map(McpReactorWebSocket::Polled)
                        .map_err(|(w, _)| ClientWebSocket::Tcp(Box::new(w)))
                }
                ClientWebSocket::P2p(raw) => {
                    let wake_poller = poller.clone();
                    raw.get_ref().set_readiness_waker(Some(Arc::new(move || {
                        wake_poller.notify().ok();
                    })));
                    Ok(McpReactorWebSocket::P2p(raw))
                }
            };
            match attached {
                Ok(ws) => {
                    guard.conns.insert(key, ActiveConn {
                        ws, ctx: pending.ctx, out: pending.out, out_rx: pending.out_rx,
                        outbox_pending: pending.pending, in_flight: 0,
                        ready: ReadyState::Handshaking { initialized: false },
                        pending_writes: VecDeque::new(), write_state: WriteState::Idle,
                        armed: ArmedInterest::Readable,
                        // Probe once immediately so frames piggybacked onto the TLS upgrade record
                        // are read without waiting for a new OS readable edge.
                        read_budget: ReadBudget::Continue,
                    });
                }
                Err(ws) => { close_raw_gracefully(ws); schedule_retry(pending.ctx); }
            }
        }

        for (key, readable, writable) in ready_events.drain(..) {
            let Some(conn) = guard.conns.get_mut(&key) else { continue };
            conn.armed = ArmedInterest::Disarmed;
            if conn.ctx.is_closed() {
                to_remove.push((key, ConnExit::HandleClosed));
                continue;
            }
            if writable && conn.write_state == WriteState::WantWrite {
                mark_worked(&mut idle);
                if !flush_conn(conn) {
                    to_remove.push((key, ConnExit::SocketClosed));
                    continue;
                }
                // Flushing TLS records may unblock buffered inbound plaintext.
                if conn.ws.is_tls() { conn.read_budget = ReadBudget::Continue; }
            }
            if readable || !writable { conn.read_budget = ReadBudget::Continue; }
        }
        remove_closed(&mut guard.conns, &mut to_remove, &mut idle);

        for (&key, conn) in &mut guard.conns {
            if let Some(exit) = check_outbox(conn, &mut idle) {
                to_remove.push((key, exit));
                continue;
            }
            if conn.ws.p2p_has_readable() {
                conn.read_budget = ReadBudget::Continue;
            }
            if conn.read_budget == ReadBudget::Continue {
                let (worked, exit) = drive_reads(conn);
                if worked { mark_worked(&mut idle); }
                // `handle_frame` (`mark_ready`) may enqueue `Outbound::ToolsChanged` while reading.
                if let Some(exit) = exit.or_else(|| check_outbox(conn, &mut idle)) {
                    to_remove.push((key, exit));
                }
            }
        }
        remove_closed(&mut guard.conns, &mut to_remove, &mut idle);
        if guard.conns.is_empty() { continue; }

        for (&key, conn) in &mut guard.conns {
            if conn.ws.is_p2p() { continue; }
            let (wanted, ev) = match conn.write_state {
                WriteState::Idle => (ArmedInterest::Readable, polling::Event::readable(key)),
                WriteState::WantWrite => (ArmedInterest::ReadWrite, polling::Event::all(key)),
            };
            if conn.armed != wanted {
                if conn.ws.modify(ev).is_err() {
                    to_remove.push((key, ConnExit::SocketClosed));
                } else {
                    conn.armed = wanted;
                }
            }
        }
        if !to_remove.is_empty() {
            remove_closed(&mut guard.conns, &mut to_remove, &mut idle);
            if guard.conns.is_empty() { continue; }
        }

        // Always poll so sibling sockets never starve when one socket hits `MAX_READS_PER_TURN`;
        // use a zero timeout when any socket still has buffered reads to continue immediately.
        let timeout = if guard.conns.values().any(|c| c.read_budget == ReadBudget::Continue) {
            Some(Duration::ZERO)
        } else {
            match step_mcp_idle(&mut idle, McpIdleEvent::Quiet { now: rune_core::time::now() }) {
                McpIdleStep::Collect => { rune_core::task::idle(); continue; }
                McpIdleStep::Wait(rem) => Some(rem),
                McpIdleStep::Park => None,
            }
        };

        events.clear();
        match poller.wait(&mut events, timeout) {
            Ok(_) => { for ev in events.iter() { ready_events.push((ev.key, ev.readable, ev.writable)); } }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}
