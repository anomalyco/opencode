//! A persistent PTY attachment from a page: the same worker as natively (`Worker::step`, the
//! connection and size machines), on a task of the page's event loop instead of a thread. The
//! snapshot and the connect ticket are HTTP reads, made on `rune_core::task` work where a request
//! waits without holding the page; the socket is the page's own `WebSocket`, whose listeners
//! queue what arrives and wake the task (`SocketWait`).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::persistent_pty::attachment_id;
use rune_core::Waker;
use rune_core::time::Instant;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

use super::{Failure, Flow, Link, Worker, WsError, WsMsg, failed, fetch, finish};
use crate::inbox::SocketWait;
use crate::pty::{SessionStatus, SharedState, TerminalConfig, WorkerCmd};

/// Hard bound on the browser WebSocket handshake (`PageWsPhase::Connecting`) so a stalled
/// terminal connect fails cleanly instead of hanging forever.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Monotonic + wall-clock sample so OS/tab sleep cannot stretch the connect timeout indefinitely.
#[derive(Clone, Copy)]
struct ClockSample {
    mono: Instant,
    wall_ms: f64,
}

impl ClockSample {
    fn now() -> Self {
        Self { mono: Instant::now(), wall_ms: js_sys::Date::now() }
    }

    fn elapsed_since(self, earlier: Self) -> Duration {
        let mono_ms = self
            .mono
            .saturating_duration_since(earlier.mono)
            .as_millis()
            .min(u64::MAX as u128) as u64;
        let wall_delta = self.wall_ms - earlier.wall_ms;
        let wall_ms = if wall_delta.is_finite() { wall_delta.max(0.0) as u64 } else { 0 };
        Duration::from_millis(mono_ms.max(wall_ms))
    }
}

/// Dummy [`Link`] used while [`PageWsPhase::Connecting`] so `Worker::step` drains `cmd_rx`
/// (reacting immediately to `WorkerCmd::Shutdown` / channel disconnect and buffering early
/// resize/input commands in `Connection::Restoring`) without reading or writing the socket.
struct ConnectingLink;

impl Link for ConnectingLink {
    fn read(&mut self) -> Result<WsMsg, WsError> {
        Err(WsError::WouldBlock)
    }

    fn send_binary(&mut self, _bytes: Vec<u8>) -> Result<(), WsError> {
        Ok(())
    }

    fn flush(&mut self) -> Result<(), WsError> {
        Ok(())
    }
}

/// Decision for one iteration of the bounded `Connecting` handshake wait.
enum ConnectStep {
    Ready,
    Failed,
    Wait(Duration),
}

fn connect_step(phase: PageWsPhase, remaining: Duration) -> ConnectStep {
    match phase {
        PageWsPhase::Open | PageWsPhase::ClosedAfterOpen => ConnectStep::Ready,
        PageWsPhase::ClosedBeforeOpen => ConnectStep::Failed,
        PageWsPhase::Connecting if remaining.is_zero() => ConnectStep::Failed,
        PageWsPhase::Connecting => ConnectStep::Wait(remaining),
    }
}

/// Starts the attachment's task; it ends with the attachment, as the native thread does.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start(
    server: Server,
    pty_id: String,
    config: TerminalConfig,
    observer: bool,
    cmd_rx: Receiver<WorkerCmd>,
    wait: Arc<SocketWait>,
    shared: Arc<SharedState>,
    waker: Waker,
) {
    wasm_bindgen_futures::spawn_local(async move {
        let id = attachment_id();
        // The reads, on task work; their answer comes back with a wake.
        let (tx, rx) = channel();
        let (read_id, read_wait) = (id.clone(), wait.clone());
        let started = rune_core::task::spawn("terminal-snapshot", move || {
            tx.send(fetch(&server, &pty_id, &read_id, observer)).ok();
            read_wait.notify();
        });
        if started.is_err() {
            return finish(&shared, &waker, failed(Failure::Failed));
        }
        let fetched = loop {
            match rx.try_recv() {
                Ok(fetched) => break fetched,
                Err(TryRecvError::Disconnected) => return finish(&shared, &waker, failed(Failure::Failed)),
                Err(TryRecvError::Empty) => wait.wait(None).await,
            }
        };
        let (snapshot, url) = match fetched {
            Ok(start) => start,
            Err(status) => return finish(&shared, &waker, status),
        };
        let Some(mut worker) = Worker::new(&config, &snapshot, &shared, &waker, &id) else { return };
        let mut connecting = ConnectingLink;
        if let Flow::End(status) = worker.step(&cmd_rx, &mut connecting) {
            if let Some(status) = status {
                finish(&shared, &waker, status);
            }
            return;
        }
        let Some(mut socket) = PageSocket::open(&url, wait.clone()) else { return worker.errored() };
        let connect_started = ClockSample::now();
        loop {
            let worker_timeout = match worker.step(&cmd_rx, &mut connecting) {
                Flow::Wait(timeout) => timeout,
                Flow::End(status) => {
                    if let Some(status) = status {
                        finish(&shared, &waker, status);
                    }
                    return;
                }
            };
            let remaining = CONNECT_TIMEOUT.saturating_sub(ClockSample::now().elapsed_since(connect_started));
            match connect_step(socket.phase(), remaining) {
                ConnectStep::Ready => break,
                ConnectStep::Failed => return worker.errored(),
                ConnectStep::Wait(remaining) => {
                    let delay = worker_timeout.map_or(remaining, |t| t.min(remaining));
                    wait.wait(Some(delay)).await;
                }
            }
        }
        finish(&shared, &waker, SessionStatus::Connected);
        let end = loop {
            // Until the socket has data, a command or a read of the snapshot wakes the task, or
            // a deadline passes; output left over from the last budget, at once.
            match worker.step(&cmd_rx, &mut socket) {
                Flow::Wait(timeout) => wait.wait(timeout).await,
                Flow::End(status) => break status,
            }
        };
        drop(socket);
        if let Some(status) = end {
            finish(&shared, &waker, status);
        }
    });
}

/// Explicit browser `WebSocket` lifecycle machine (replaces `open`/`closed` booleans).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PageWsPhase {
    #[default]
    Connecting,
    Open,
    ClosedBeforeOpen,
    ClosedAfterOpen,
}

#[derive(Clone, Copy)]
enum PageWsEvent {
    Opened,
    Closed,
}

impl PageWsPhase {
    /// Transitions on a socket lifecycle callback; returns `true` when a close frame should be queued.
    fn step(&mut self, event: PageWsEvent) -> bool {
        let (next, emit_close) = match (*self, event) {
            (Self::Connecting, PageWsEvent::Opened) => (Self::Open, false),
            (Self::Connecting, PageWsEvent::Closed) => (Self::ClosedBeforeOpen, true),
            (Self::Open, PageWsEvent::Closed) => (Self::ClosedAfterOpen, true),
            (same, _) => (same, false),
        };
        *self = next;
        emit_close
    }

    fn is_closed(self) -> bool {
        matches!(self, Self::ClosedBeforeOpen | Self::ClosedAfterOpen)
    }
}

/// What the socket's listeners have handed the task.
#[derive(Default)]
struct State {
    phase: PageWsPhase,
    messages: VecDeque<WsMsg>,
}

/// The page's `WebSocket`, read through [`Link`]: messages in arrival order, then the close.
struct PageSocket {
    ws: web_sys::WebSocket,
    state: Rc<RefCell<State>>,
    _listeners: [Closure<dyn FnMut(web_sys::Event)>; 4],
}

impl PageSocket {
    fn open(url: &str, wait: Arc<SocketWait>) -> Option<PageSocket> {
        let ws = web_sys::WebSocket::new(url).ok()?;
        ws.set_binary_type(web_sys::BinaryType::Arraybuffer);
        let state = Rc::new(RefCell::new(State::default()));
        let listener = |on: fn(&mut State, web_sys::Event)| {
            let (state, wait) = (state.clone(), wait.clone());
            Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
                on(&mut state.borrow_mut(), event);
                wait.notify();
            })
        };
        let listeners = [
            listener(|s, _| {
                s.phase.step(PageWsEvent::Opened);
            }),
            listener(|s, event| {
                let Some(m) = event.dyn_ref::<web_sys::MessageEvent>() else { return };
                let data = m.data();
                let message = match data.as_string() {
                    Some(text) => WsMsg::Text(text),
                    None => WsMsg::Binary(js_sys::Uint8Array::new(&data).to_vec()),
                };
                s.messages.push_back(message);
            }),
            // A close after an error says the rest (a dropped connection closes with 1006).
            listener(|_, _| {}),
            listener(|s, event| {
                if !s.phase.step(PageWsEvent::Closed) {
                    return;
                }
                let code = event.dyn_ref::<web_sys::CloseEvent>().map(|c| c.code());
                s.messages.push_back(WsMsg::Close(code));
            }),
        ];
        ws.set_onopen(Some(listeners[0].as_ref().unchecked_ref()));
        ws.set_onmessage(Some(listeners[1].as_ref().unchecked_ref()));
        ws.set_onerror(Some(listeners[2].as_ref().unchecked_ref()));
        ws.set_onclose(Some(listeners[3].as_ref().unchecked_ref()));
        Some(PageSocket { ws, state, _listeners: listeners })
    }

    fn phase(&self) -> PageWsPhase {
        self.state.borrow().phase
    }

    fn close(&self) {
        self.ws.set_onopen(None);
        self.ws.set_onmessage(None);
        self.ws.set_onerror(None);
        self.ws.set_onclose(None);
        if matches!(
            self.ws.ready_state(),
            web_sys::WebSocket::CONNECTING | web_sys::WebSocket::OPEN
        ) && self.ws.close_with_code(1000).is_err()
        {
            self.ws.close().ok();
        }
    }
}

impl Drop for PageSocket {
    fn drop(&mut self) {
        self.close();
    }
}

impl Link for PageSocket {
    fn read(&mut self) -> Result<WsMsg, WsError> {
        let mut state = self.state.borrow_mut();
        match state.messages.pop_front() {
            Some(message) => Ok(message),
            None if state.phase.is_closed() => Err(WsError::Closed),
            None => Err(WsError::WouldBlock),
        }
    }

    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), WsError> {
        self.ws.send_with_u8_array(&bytes).map_err(|_| WsError::Closed)
    }

    /// The browser sends what it was given on its own.
    fn flush(&mut self) -> Result<(), WsError> {
        Ok(())
    }
}
