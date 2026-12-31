//! A persistent PTY attachment from a page: the same worker as natively (`Worker::step`, the
//! connection and size machines), on a task of the page's event loop instead of a thread. The
//! snapshot and the connect ticket are async HTTP reads awaited on that task without holding the
//! page; the socket is the page's own `WebSocket`, whose listeners queue what arrives and wake the
//! task (`SocketWait`).
//!
//! To keep browser `bfcache` unblocked, `pagehide` synchronously closes any open `WebSocket` and
//! parks the worker in [`PageLifecycle::Suspended`]; `pageshow` transitions to
//! [`PageLifecycle::ReattachPending`] so the task fetches a fresh generation-stamped ticket and
//! reattaches while replaying any buffered keyboard, paste, resize, and persistence commands.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::task::Poll;
use std::time::Duration;

use opencode_kit::async_task::spawn_async;
use opencode_kit::client::Server;
use opencode_kit::persistent_pty::{PersistentPtySnapshot, attachment_id};
use rune_core::Waker;
use rune_core::time::Instant;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

use super::{Failure, Flow, Link, Worker, WsError, WsMsg, failed, fetch, finish};
use crate::inbox::SocketWait;
use crate::pty::{SessionStatus, SharedState, TerminalConfig, WorkerCmd};
use crate::wasm::{self, FrameCap, LoadStatus};

/// Hard bound on the browser WebSocket handshake (`PageWsPhase::Connecting`) so a stalled
/// terminal connect fails cleanly instead of hanging forever.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum commands retained while suspended (`pagehide`), fetching a reconnect ticket, or
/// completing the WebSocket handshake so input/paste/resize/persist are preserved without
/// unbounded memory growth.
const MAX_BUFFERED_CMDS: usize = 256;

/// Hard byte cap on WebSocket frames buffered while waiting for `terminal.wasm` to finish loading.
const MAX_PRE_WORKER_WS_BYTES: usize = 8 * 1024 * 1024;
const ENGINE_LOAD_FAILED: &str = "Failed to load terminal engine";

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

/// Explicit phase while waiting for both the `WebSocket` handshake and lazy `terminal.wasm`.
#[derive(Clone, Copy)]
enum AttachReady {
    Connecting { started: ClockSample },
    WaitingModule,
}

enum ReadyStep {
    Ready,
    Suspended,
    Failed((SessionStatus, bool)),
    Wait(Option<Duration>),
}

impl AttachReady {
    fn step(&mut self, ws: PageWsPhase, overflowed: bool, module: LoadStatus) -> ReadyStep {
        if module == LoadStatus::Failed {
            return ReadyStep::Failed((SessionStatus::Failed(ENGINE_LOAD_FAILED.into()), false));
        }
        if ws == PageWsPhase::Suspended {
            return ReadyStep::Suspended;
        }
        if overflowed {
            return ReadyStep::Failed(failed(Failure::Disconnected));
        }
        match *self {
            Self::Connecting { started } => match ws {
                PageWsPhase::Open | PageWsPhase::ClosedAfterOpen => {
                    *self = Self::WaitingModule;
                    if module == LoadStatus::Ready { ReadyStep::Ready } else { ReadyStep::Wait(None) }
                }
                PageWsPhase::ClosedBeforeOpen => ReadyStep::Failed(failed(Failure::Failed)),
                PageWsPhase::Connecting => {
                    let rem = CONNECT_TIMEOUT.saturating_sub(ClockSample::now().elapsed_since(started));
                    if rem.is_zero() { ReadyStep::Failed(failed(Failure::Failed)) } else { ReadyStep::Wait(Some(rem)) }
                }
                PageWsPhase::Suspended => ReadyStep::Suspended,
            },
            Self::WaitingModule => {
                if module == LoadStatus::Ready { ReadyStep::Ready } else { ReadyStep::Wait(None) }
            }
        }
    }
}

/// Bounded FIFO buffer for terminal commands arriving while suspended (`pagehide`), fetching a
/// reconnect ticket, or completing the WebSocket handshake. Preserves strict arrival order and
/// replays into [`Worker::step`] once the socket opens.
#[derive(Default)]
struct BufferedCmds {
    queue: VecDeque<WorkerCmd>,
    last_resize: Option<WorkerCmd>,
}

impl BufferedCmds {
    fn is_control(cmd: &WorkerCmd) -> bool {
        matches!(cmd, WorkerCmd::SetTheme(_) | WorkerCmd::Persist(_) | WorkerCmd::Show(_))
    }

    fn push(&mut self, cmd: WorkerCmd) {
        match cmd {
            WorkerCmd::Nudge => return,
            WorkerCmd::MouseMove(_) => {
                self.queue.retain(|c| !matches!(c, WorkerCmd::MouseMove(_)));
            }
            WorkerCmd::Resize { .. } => {
                self.last_resize = Some(cmd);
                return;
            }
            WorkerCmd::SetTheme(_) => {
                if let Some(slot) = self.queue.iter_mut().find(|c| matches!(c, WorkerCmd::SetTheme(_))) {
                    *slot = cmd;
                    return;
                }
            }
            _ => {}
        }
        if self.queue.len() >= MAX_BUFFERED_CMDS {
            if let Some(pos) = self.queue.iter().position(|c| !Self::is_control(c)) {
                self.queue.remove(pos);
            } else {
                self.queue.pop_front();
            }
        }
        self.queue.push_back(cmd);
    }

    /// Drains pending commands from `cmd_rx` into the buffer; returns `false` on `Shutdown` or
    /// channel disconnect so the task exits immediately.
    fn drain_from(&mut self, cmd_rx: &Receiver<WorkerCmd>) -> bool {
        loop {
            match cmd_rx.try_recv() {
                Ok(WorkerCmd::Shutdown) | Err(TryRecvError::Disconnected) => return false,
                Ok(cmd) => self.push(cmd),
                Err(TryRecvError::Empty) => return true,
            }
        }
    }

    /// Keeps the active worker's latest pane size across `pagehide` -> `pageshow` rebuilds.
    fn preserve_worker_resize(&mut self, worker: &Worker<'_>) {
        if let Some(cmd) = worker.latest_resize_cmd() {
            self.last_resize.get_or_insert(cmd);
        }
    }

    /// Replays all buffered commands in strict FIFO order into `worker` once `socket` is open.
    fn replay_into(&mut self, worker: &mut Worker<'_>, socket: &mut impl Link) -> Flow {
        if self.last_resize.is_none() && self.queue.is_empty() {
            return Flow::Wait(None);
        }
        let (replay_tx, replay_rx) = channel();
        if let Some(resize) = self.last_resize.take()
            && replay_tx.send(resize).is_err()
        {
            return Flow::Wait(None);
        }
        while let Some(cmd) = self.queue.pop_front() {
            if replay_tx.send(cmd).is_err() {
                break;
            }
        }
        // Keep `replay_tx` alive across `worker.step` so draining terminates on `Empty`, not
        // `Disconnected`.
        let flow = worker.step(&replay_rx, socket);
        drop(replay_tx);
        drop(replay_rx);
        flow
    }
}

/// Explicit browser page lifecycle state machine for `bfcache`-safe PTY WebSocket suspension.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PageLifecycle {
    /// Page is active; WebSocket may connect and stream normally.
    #[default]
    Active,
    /// `pagehide` fired; any open WebSocket was synchronously closed to unblock `bfcache`.
    Suspended,
    /// `pageshow` fired after `Suspended`; the task must fetch a fresh ticket and reattach.
    ReattachPending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageLifecycleEvent {
    PageHide,
    PageShow,
    ReattachStarted,
}

impl PageLifecycle {
    fn step(&mut self, event: PageLifecycleEvent) -> bool {
        let next = match (*self, event) {
            (_, PageLifecycleEvent::PageHide) => Self::Suspended,
            (Self::Suspended, PageLifecycleEvent::PageShow) => Self::ReattachPending,
            (Self::ReattachPending, PageLifecycleEvent::ReattachStarted) => Self::Active,
            (same, _) => same,
        };
        let changed = next != *self;
        *self = next;
        changed
    }
}

/// Shared handle letting `pagehide` synchronously close the live `WebSocket` before the browser
/// checks `bfcache` eligibility at the end of `pagehide` dispatch, and stamping each suspend /
/// resume cycle with a monotonic `generation` so pre-suspension tickets are discarded cleanly.
#[derive(Default)]
struct PageControl {
    lifecycle: PageLifecycle,
    generation: u64,
    active_ws: Option<(web_sys::WebSocket, Rc<RefCell<State>>)>,
    active_fetch: Option<(String, Arc<AtomicBool>)>,
}

impl PageControl {
    fn set_active_socket(&mut self, socket: &PageSocket) {
        self.active_ws = Some((socket.ws.clone(), socket.state.clone()));
    }

    fn clear_active_socket(&mut self) {
        self.active_ws = None;
    }

    fn set_active_fetch(&mut self, tag: String, cancelled: Arc<AtomicBool>) {
        self.active_fetch = Some((tag, cancelled));
    }

    fn clear_active_fetch(&mut self, tag: &str) {
        if self.active_fetch.as_ref().is_some_and(|(active, _)| active == tag) {
            self.active_fetch = None;
        }
    }

    fn close_for_pagehide(&mut self) -> Option<String> {
        if let Some((ws, state)) = self.active_ws.take() {
            state.borrow_mut().phase.step(PageWsEvent::Suspended);
            close_ws_handle(&ws);
        }
        self.active_fetch.take().map(|(tag, cancelled)| {
            cancelled.store(true, Ordering::Release);
            tag
        })
    }

    fn is_stale(&self, generation: u64) -> bool {
        self.generation != generation || self.lifecycle == PageLifecycle::Suspended
    }
}

/// Registers `window` `pagehide` and `pageshow` listeners and removes both on drop.
struct PageLifecycleGuard {
    window: web_sys::Window,
    on_pagehide: Closure<dyn FnMut(web_sys::Event)>,
    on_pageshow: Closure<dyn FnMut(web_sys::Event)>,
}

impl PageLifecycleGuard {
    fn attach(control: &Rc<RefCell<PageControl>>, wait: &Arc<SocketWait>) -> Option<Self> {
        let window = web_sys::window()?;
        let on_pagehide = {
            let control = Rc::clone(control);
            let wait = Arc::clone(wait);
            Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
                let fetch_tag = {
                    let mut ctrl = control.borrow_mut();
                    ctrl.generation = ctrl.generation.wrapping_add(1);
                    ctrl.lifecycle.step(PageLifecycleEvent::PageHide);
                    ctrl.close_for_pagehide()
                };
                if let Some(tag) = fetch_tag {
                    let _ = ureq_web::abort_tag(&tag);
                }
                wait.notify();
            })
        };
        let on_pageshow = {
            let control = Rc::clone(control);
            let wait = Arc::clone(wait);
            Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
                let changed = {
                    let mut ctrl = control.borrow_mut();
                    let changed = ctrl.lifecycle.step(PageLifecycleEvent::PageShow);
                    if changed {
                        ctrl.generation = ctrl.generation.wrapping_add(1);
                    }
                    changed
                };
                if changed {
                    wait.notify();
                }
            })
        };
        window.add_event_listener_with_callback("pagehide", on_pagehide.as_ref().unchecked_ref()).ok();
        window.add_event_listener_with_callback("pageshow", on_pageshow.as_ref().unchecked_ref()).ok();
        Some(Self { window, on_pagehide, on_pageshow })
    }
}

impl Drop for PageLifecycleGuard {
    fn drop(&mut self) {
        self.window.remove_event_listener_with_callback("pagehide", self.on_pagehide.as_ref().unchecked_ref()).ok();
        self.window.remove_event_listener_with_callback("pageshow", self.on_pageshow.as_ref().unchecked_ref()).ok();
    }
}

/// Waits while [`PageLifecycle::Suspended`] (with no open `WebSocket`), buffering incoming
/// commands and returning `false` if the terminal was shut down while hidden.
async fn wait_while_suspended(
    control: &Rc<RefCell<PageControl>>,
    cmd_rx: &Receiver<WorkerCmd>,
    buffered: &mut BufferedCmds,
    wait: &Arc<SocketWait>,
) -> bool {
    loop {
        if !buffered.drain_from(cmd_rx) {
            return false;
        }
        let lifecycle = control.borrow().lifecycle;
        match lifecycle {
            PageLifecycle::Suspended => wait.wait(None).await,
            PageLifecycle::ReattachPending => {
                control.borrow_mut().lifecycle.step(PageLifecycleEvent::ReattachStarted);
                return true;
            }
            PageLifecycle::Active => return true,
        }
    }
}

enum FetchOutcome {
    Ready(Result<(PersistentPtySnapshot, String), (SessionStatus, bool)>),
    Stale,
    Shutdown,
}

/// RAII guard registering the active `"terminal-snapshot"` abort tag with [`PageControl`] and
/// aborting any in-flight `ureq_web` fetch on early exit (`pagehide` / `Stale` or
/// `WorkerCmd::Shutdown`) so stale requests never pin an HTTP connection or in-flight task.
struct FetchAbortGuard {
    tag: String,
    cancelled: Arc<AtomicBool>,
    control: Rc<RefCell<PageControl>>,
    completed: bool,
}

impl FetchAbortGuard {
    fn new(tag: String, cancelled: Arc<AtomicBool>, control: &Rc<RefCell<PageControl>>) -> Self {
        control.borrow_mut().set_active_fetch(tag.clone(), Arc::clone(&cancelled));
        Self { tag, cancelled, control: Rc::clone(control), completed: false }
    }
}

impl Drop for FetchAbortGuard {
    fn drop(&mut self) {
        self.control.borrow_mut().clear_active_fetch(&self.tag);
        if !self.completed {
            self.cancelled.store(true, Ordering::Release);
            let _ = ureq_web::abort_tag(&self.tag);
        }
    }
}

/// Fetches a fresh snapshot and one-use connect ticket stamped with `fetch_gen`, buffering
/// incoming terminal commands and immediately aborting / discarding stale pre-suspension or
/// shutdown requests via [`ureq_web::with_abort_tag_async`] and [`ureq_web::abort_tag`].
#[allow(clippy::too_many_arguments)]
async fn fetch_ticket(
    server: &Server,
    pty_id: &str,
    id: &str,
    observer: bool,
    fetch_gen: u64,
    control: &Rc<RefCell<PageControl>>,
    cmd_rx: &Receiver<WorkerCmd>,
    buffered: &mut BufferedCmds,
    wait: &Arc<SocketWait>,
) -> FetchOutcome {
    let tag = format!("terminal-snapshot:{id}:{fetch_gen}");
    let cancelled = Arc::new(AtomicBool::new(false));
    let mut abort_guard = FetchAbortGuard::new(tag.clone(), Arc::clone(&cancelled), control);
    let mut fetch_fut = std::pin::pin!(ureq_web::with_abort_tag_async(&tag, fetch(server, pty_id, id, observer)));
    loop {
        if !buffered.drain_from(cmd_rx) {
            return FetchOutcome::Shutdown;
        }
        if control.borrow().is_stale(fetch_gen) {
            return FetchOutcome::Stale;
        }
        let next = {
            let mut wait_fut = std::pin::pin!(wait.wait(None));
            poll_fn(|cx| {
                if let Poll::Ready(res) = fetch_fut.as_mut().poll(cx) {
                    return Poll::Ready(Some(res));
                }
                if wait_fut.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(None);
                }
                Poll::Pending
            })
            .await
        };
        let Some((fetched, aborted)) = next else {
            continue;
        };
        if !buffered.drain_from(cmd_rx) {
            return FetchOutcome::Shutdown;
        }
        if control.borrow().is_stale(fetch_gen) {
            return FetchOutcome::Stale;
        }
        abort_guard.completed = true;
        if aborted || cancelled.load(Ordering::Acquire) {
            return FetchOutcome::Ready(Err(failed(Failure::Failed)));
        }
        return FetchOutcome::Ready(fetched);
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
    drop(spawn_async("terminal-pty", async move {
        let control = Rc::new(RefCell::new(PageControl::default()));
        let _lifecycle_guard = PageLifecycleGuard::attach(&control, &wait);
        let mut buffered = BufferedCmds::default();

        'attach: loop {
            let lifecycle = control.borrow().lifecycle;
            if lifecycle == PageLifecycle::Suspended
                && !wait_while_suspended(&control, &cmd_rx, &mut buffered, &wait).await
            {
                return;
            }
            let fetch_gen = {
                let mut ctrl = control.borrow_mut();
                ctrl.lifecycle.step(PageLifecycleEvent::ReattachStarted);
                ctrl.generation
            };
            let id = attachment_id();
            // Load `terminal.wasm` (or retry after a prior failure) concurrently with the ticket.
            let _ = wasm::ensure_loaded(&wait);
            let fetched = match fetch_ticket(
                &server,
                &pty_id,
                &id,
                observer,
                fetch_gen,
                &control,
                &cmd_rx,
                &mut buffered,
                &wait,
            )
            .await
            {
                FetchOutcome::Ready(res) => res,
                FetchOutcome::Stale => continue 'attach,
                FetchOutcome::Shutdown => return,
            };
            let (snapshot, url) = match fetched {
                Ok(start) => start,
                Err(status) => {
                    if control.borrow().is_stale(fetch_gen) {
                        continue 'attach;
                    }
                    return finish(&shared, &waker, status);
                }
            };
            if control.borrow().is_stale(fetch_gen) {
                continue 'attach;
            }
            // Open immediately so the one-use connect ticket never expires while `terminal.wasm` loads.
            let Some(mut socket) = PageSocket::open(&url, wait.clone()) else {
                if control.borrow().is_stale(fetch_gen) {
                    continue 'attach;
                }
                return finish(&shared, &waker, failed(Failure::Failed));
            };
            control.borrow_mut().set_active_socket(&socket);
            let mut ready_phase = AttachReady::Connecting { started: ClockSample::now() };
            loop {
                if !buffered.drain_from(&cmd_rx) {
                    control.borrow_mut().clear_active_socket();
                    drop(socket);
                    return;
                }
                if control.borrow().is_stale(fetch_gen) {
                    control.borrow_mut().clear_active_socket();
                    drop(socket);
                    continue 'attach;
                }
                match ready_phase.step(socket.phase(), socket.overflowed(), wasm::status()) {
                    ReadyStep::Ready => break,
                    ReadyStep::Suspended => {
                        control.borrow_mut().clear_active_socket();
                        drop(socket);
                        continue 'attach;
                    }
                    ReadyStep::Failed(status) => {
                        control.borrow_mut().clear_active_socket();
                        drop(socket);
                        if control.borrow().is_stale(fetch_gen) {
                            continue 'attach;
                        }
                        return finish(&shared, &waker, status);
                    }
                    ReadyStep::Wait(remaining) => {
                        wasm::subscribe(&wait);
                        wait.wait(remaining).await;
                    }
                }
            }
            socket.release_pre_worker_cap();
            let Some(mut worker) = Worker::new(&config, &snapshot, &shared, &waker, &id) else {
                control.borrow_mut().clear_active_socket();
                drop(socket);
                return finish(&shared, &waker, (SessionStatus::Failed(ENGINE_LOAD_FAILED.into()), false));
            };
            finish(&shared, &waker, (SessionStatus::Connected, false));
            if let Flow::End(status) = buffered.replay_into(&mut worker, &mut socket) {
                control.borrow_mut().clear_active_socket();
                drop(socket);
                if control.borrow().is_stale(fetch_gen) {
                    buffered.preserve_worker_resize(&worker);
                    continue 'attach;
                }
                if let Some(status) = status {
                    finish(&shared, &waker, status);
                }
                return;
            }
            let end = loop {
                if control.borrow().is_stale(fetch_gen) || socket.phase() == PageWsPhase::Suspended {
                    buffered.preserve_worker_resize(&worker);
                    control.borrow_mut().clear_active_socket();
                    drop(socket);
                    continue 'attach;
                }
                // Until the socket has data, a command or a read of the snapshot wakes the task, or
                // a deadline passes; output left over from the last budget, at once.
                match worker.step(&cmd_rx, &mut socket) {
                    Flow::Wait(timeout) => wait.wait(timeout).await,
                    Flow::End(status) => break status,
                }
            };
            control.borrow_mut().clear_active_socket();
            drop(socket);
            if control.borrow().is_stale(fetch_gen) {
                buffered.preserve_worker_resize(&worker);
                continue 'attach;
            }
            if let Some(status) = end {
                finish(&shared, &waker, status);
            }
            return;
        }
    }));
}

/// Explicit browser `WebSocket` lifecycle machine (replaces `open`/`closed` booleans).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PageWsPhase {
    #[default]
    Connecting,
    Open,
    /// Closed intentionally on `pagehide` to unblock `bfcache`; reattaches on `pageshow`.
    Suspended,
    ClosedBeforeOpen,
    ClosedAfterOpen,
}

#[derive(Clone, Copy)]
enum PageWsEvent {
    Opened,
    Suspended,
    Closed,
}

impl PageWsPhase {
    /// Transitions on a socket lifecycle callback; returns `true` when a close frame should be queued.
    fn step(&mut self, event: PageWsEvent) -> bool {
        let (next, emit_close) = match (*self, event) {
            (Self::Connecting, PageWsEvent::Opened) => (Self::Open, false),
            (Self::Connecting | Self::Open, PageWsEvent::Suspended) => (Self::Suspended, false),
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
    cap: FrameCap,
    messages: VecDeque<WsMsg>,
}

fn close_ws_handle(ws: &web_sys::WebSocket) {
    ws.set_onopen(None);
    ws.set_onmessage(None);
    ws.set_onerror(None);
    ws.set_onclose(None);
    if matches!(
        ws.ready_state(),
        web_sys::WebSocket::CONNECTING | web_sys::WebSocket::OPEN
    ) && ws.close_with_code(1000).is_err()
    {
        ws.close().ok();
    }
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
            {
                let (state, wait, ws_ref) = (state.clone(), wait.clone(), ws.clone());
                Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
                    let Some(m) = event.dyn_ref::<web_sys::MessageEvent>() else { return };
                    let data = m.data();
                    let message = if let Some(buf) = data.dyn_ref::<js_sys::ArrayBuffer>() {
                        WsMsg::Binary(js_sys::Uint8Array::new(buf).to_vec())
                    } else if let Some(text) = data.as_string() {
                        WsMsg::Text(text)
                    } else {
                        WsMsg::Binary(js_sys::Uint8Array::new(&data).to_vec())
                    };
                    let msg_len = match &message {
                        WsMsg::Text(t) => t.len(),
                        WsMsg::Binary(b) => b.len(),
                        WsMsg::Close(_) => 0,
                    };
                    let mut overflowed = false;
                    {
                        let mut s = state.borrow_mut();
                        match s.cap {
                            FrameCap::Bounded { bytes } if bytes.saturating_add(msg_len) > MAX_PRE_WORKER_WS_BYTES => {
                                s.cap = FrameCap::Overflowed;
                                overflowed = true;
                                if s.phase.step(PageWsEvent::Closed) {
                                    s.messages.push_back(WsMsg::Close(None));
                                }
                            }
                            FrameCap::Bounded { ref mut bytes } => {
                                *bytes += msg_len;
                                s.messages.push_back(message);
                            }
                            FrameCap::Overflowed => {}
                            FrameCap::Unbounded => s.messages.push_back(message),
                        }
                    }
                    if overflowed {
                        close_ws_handle(&ws_ref);
                    }
                    wait.notify();
                })
            },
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

    fn overflowed(&self) -> bool {
        self.state.borrow().cap == FrameCap::Overflowed
    }

    fn release_pre_worker_cap(&self) {
        let mut s = self.state.borrow_mut();
        if matches!(s.cap, FrameCap::Bounded { .. }) {
            s.cap = FrameCap::Unbounded;
        }
    }

    fn close(&self) {
        close_ws_handle(&self.ws);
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
            None if state.phase == PageWsPhase::Suspended => Err(WsError::WouldBlock),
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
