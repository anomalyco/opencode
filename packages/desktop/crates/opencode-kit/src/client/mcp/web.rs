//! Client MCP from a page. A page's `WebSocket` can't carry the `Authorization` header, so it
//! first asks for a one-use ticket (`POST /api/experimental/client-mcp/token`, with the header
//! and `x-opencode-ticket: 1`, as official `packages/client` does from a browser) and opens the
//! socket with it; then it serves the same JSON-RPC as natively (`handle_frame`), on a task of the
//! page's event loop that waits on the socket and never on the main thread.

#![forbid(unsafe_code)]

mod machine;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use rune_core::Waker;
use serde_json::Value;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;

use self::machine::{
    BackoffConfig, ClockSample, Effect, Event, RESUME_IDLE_MS, SLEEP_JUMP_MS, SLEEP_WATCH_MS,
    SocketEvent, SocketState, State, step,
};
use super::{
    CallSink, ClientMcpOptions, Conn, FrameAction, Outbox, SendOutcome, Shared, handle_frame, lock,
    outbound_message, transition,
};
use crate::async_task::{BoxFuture, spawn_async};
use crate::client::web::{is_window_online, note_window_online};
use crate::client::{Server, encode_component};

/// Hard bound on `POST /api/experimental/client-mcp/token` (headers + body) so a stalled token
/// fetch never hangs the worker indefinitely.
const TOKEN_FETCH_TIMEOUT_MS: u64 = 10_000;

/// Cancels a pending `setTimeout` when dropped early.
struct ClearTimeout(Option<i32>);

impl Drop for ClearTimeout {
    fn drop(&mut self) {
        if let (Some(window), Some(handle)) = (web_sys::window(), self.0) {
            window.clear_timeout_with_handle(handle);
        }
    }
}

struct McpControl {
    cfg: BackoffConfig,
    loopback: bool,
    state: State,
    /// Last wire activity (socket open or received frame) or recovery start; used on foreground
    /// return so healthy active sockets are not disrupted after long background intervals.
    last_activity: ClockSample,
    active_abort: Option<web_sys::AbortController>,
    active_ws: Option<web_sys::WebSocket>,
    wake: Option<js_sys::Function>,
    socket_events: Option<Weak<RefCell<Events>>>,
}

impl McpControl {
    fn new(cfg: BackoffConfig, loopback: bool) -> Rc<RefCell<Self>> {
        let now = ClockSample::now();
        let online = web_sys::window().is_none_or(|w| is_window_online(&w, loopback));
        let state = if online { State::DialReady { delay: cfg.reconnect_min } } else { State::Offline };
        Rc::new(RefCell::new(Self {
            cfg,
            loopback,
            state,
            last_activity: now,
            active_abort: None,
            active_ws: None,
            wake: None,
            socket_events: None,
        }))
    }
}

fn lifecycle_state(control: &Rc<RefCell<McpControl>>) -> State { control.borrow().state }
fn socket_state(events: &Rc<RefCell<Events>>) -> SocketState { events.borrow().state }
fn is_closed(shared: &Shared) -> bool { lock(&shared.state).conn.closed() }

fn close_ws_handle(ws: &web_sys::WebSocket) {
    ws.set_onopen(None);
    ws.set_onclose(None);
    ws.set_onerror(None);
    ws.set_onmessage(None);
    if matches!(ws.ready_state(), web_sys::WebSocket::CONNECTING | web_sys::WebSocket::OPEN)
        && ws.close_with_code(1000).is_err()
    {
        ws.close().ok();
    }
}

fn apply_event(control: &Rc<RefCell<McpControl>>, event: Event) {
    let (ws, abort, wake, socket_events) = {
        let mut ctrl = control.borrow_mut();
        let cfg = ctrl.cfg;
        if matches!(
            event,
            Event::CameOnline
                | Event::PageShow { online: true, .. }
                | Event::Resume { online: true }
                | Event::BeginTokenFetch
                | Event::SocketInitialized
        ) {
            ctrl.last_activity = ClockSample::now();
        }
        match step(&mut ctrl.state, event, cfg) {
            Effect::None => (None, None, None, None),
            fx @ (Effect::Interrupt | Effect::Suspend) => (
                if fx == Effect::Suspend { ctrl.active_ws.take() } else { None },
                ctrl.active_abort.take(),
                ctrl.wake.take(),
                ctrl.socket_events.as_ref().and_then(Weak::upgrade),
            ),
        }
    };
    if let Some(ws) = ws {
        close_ws_handle(&ws);
    }
    if let Some(abort) = abort {
        abort.abort();
    }
    if let Some(wake) = wake {
        wake.call0(&JsValue::NULL).ok();
    }
    if let Some(events) = socket_events {
        let sock_wake = events.borrow_mut().wake.take();
        if let Some(sock_wake) = sock_wake {
            sock_wake.call0(&JsValue::NULL).ok();
        }
    }
}

type ListenerEntry = (&'static str, Closure<dyn FnMut()>);

fn bind_listener(target: &web_sys::EventTarget, name: &'static str, cb: impl FnMut() + 'static) -> ListenerEntry {
    let closure = Closure::<dyn FnMut()>::new(cb);
    target.add_event_listener_with_callback(name, closure.as_ref().unchecked_ref()).ok();
    (name, closure)
}

/// RAII listener guard attaching `online`, `offline`, `pagehide`, `pageshow`,
/// `visibilitychange`, `freeze`, and `resume` events and removing all cleanly on drop.
struct PageListeners {
    window: web_sys::Window,
    win_listeners: [ListenerEntry; 3],
    on_pageshow: Closure<dyn FnMut(web_sys::PageTransitionEvent)>,
    doc: Option<(web_sys::Document, [ListenerEntry; 3])>,
}

impl PageListeners {
    fn attach(control: &Rc<RefCell<McpControl>>) -> Option<Self> {
        let window = web_sys::window()?;
        let loopback = control.borrow().loopback;
        let (c1, c2, c3) = (Rc::clone(control), Rc::clone(control), Rc::clone(control));
        let win_off = window.clone();
        let win_listeners = [
            bind_listener(&window, "online", move || {
                note_window_online();
                apply_event(&c1, Event::CameOnline);
            }),
            bind_listener(&window, "offline", move || {
                if !is_window_online(&win_off, loopback) {
                    apply_event(&c2, Event::WentOffline);
                }
            }),
            bind_listener(&window, "pagehide", move || apply_event(&c3, Event::PageHide)),
        ];
        let (c, win) = (Rc::clone(control), window.clone());
        let on_pageshow = Closure::<dyn FnMut(web_sys::PageTransitionEvent)>::new(move |ev: web_sys::PageTransitionEvent| {
            apply_event(&c, Event::PageShow { persisted: ev.persisted(), online: is_window_online(&win, loopback) });
        });
        window.add_event_listener_with_callback("pageshow", on_pageshow.as_ref().unchecked_ref()).ok();
        let doc = window.document().map(|document| {
            let (c1, win1, d1) = (Rc::clone(control), window.clone(), document.clone());
            let (c2, c3, win3) = (Rc::clone(control), Rc::clone(control), window.clone());
            let listeners = [
                bind_listener(&document, "visibilitychange", move || {
                    if d1.hidden() { return; }
                    let last = c1.borrow().last_activity;
                    let idle_past_threshold = ClockSample::now().elapsed_ms_since(last) >= RESUME_IDLE_MS;
                    apply_event(&c1, Event::BecameVisible { online: is_window_online(&win1, loopback), idle_past_threshold });
                }),
                bind_listener(&document, "freeze", move || apply_event(&c2, Event::Freeze)),
                bind_listener(&document, "resume", move || {
                    apply_event(&c3, Event::Resume { online: is_window_online(&win3, loopback) });
                }),
            ];
            (document, listeners)
        });
        Some(Self { window, win_listeners, on_pageshow, doc })
    }
}

impl Drop for PageListeners {
    fn drop(&mut self) {
        for (name, cb) in &self.win_listeners {
            self.window.remove_event_listener_with_callback(name, cb.as_ref().unchecked_ref()).ok();
        }
        self.window.remove_event_listener_with_callback("pageshow", self.on_pageshow.as_ref().unchecked_ref()).ok();
        if let Some((document, listeners)) = &self.doc {
            for (name, cb) in listeners {
                document.remove_event_listener_with_callback(name, cb.as_ref().unchecked_ref()).ok();
            }
        }
    }
}

#[derive(Default)]
struct Events {
    state: SocketState,
    frames: Vec<String>,
    wake: Option<js_sys::Function>,
}

impl Events {
    fn step(&mut self, event: SocketEvent) -> Option<js_sys::Function> {
        match event {
            SocketEvent::Open if self.state == SocketState::Connecting => self.state = SocketState::Open,
            SocketEvent::Open => {}
            SocketEvent::Close => {
                self.state = match self.state {
                    SocketState::Connecting | SocketState::Failed => SocketState::Failed,
                    SocketState::Open | SocketState::Closed => SocketState::Closed,
                };
            }
            SocketEvent::Message(frame) => self.frames.push(frame),
        }
        self.wake.take()
    }
}

fn dispatch(events: &Rc<RefCell<Events>>, event: SocketEvent) {
    let wake = events.borrow_mut().step(event);
    if let Some(wake) = wake {
        wake.call0(&JsValue::NULL).ok();
    }
}

thread_local! {
    /// Each open socket's events, by its outbox's bell: a reply or a changed tool list from the
    /// app wakes the task, which otherwise sleeps until the socket hands it something.
    static BELLS: RefCell<rune_core::HashMap<u64, Weak<RefCell<Events>>>> = RefCell::default();
    /// Each live worker's lifecycle control handle, by `Shared::close_bell`: `ClientMcp::close()`
    /// wakes the worker immediately across every phase with zero polling timers.
    static CLOSE_BELLS: RefCell<rune_core::HashMap<u64, Weak<RefCell<McpControl>>>> = RefCell::default();
    static NEXT_BELL: Cell<u64> = const { Cell::new(0) };
}

pub(super) fn alloc_close_bell() -> u64 {
    NEXT_BELL.with(|n| n.replace(n.get().wrapping_add(1)))
}

/// Wakes the task serving the socket behind `bell`, if it's waiting.
pub(super) fn ring(bell: u64) {
    let Some(events) = BELLS.with(|b| b.borrow().get(&bell).and_then(Weak::upgrade)) else { return };
    let wake = events.borrow_mut().wake.take();
    if let Some(wake) = wake {
        wake.call0(&JsValue::NULL).ok();
    }
}

/// Notifies the worker registered under `bell` that `ClientMcp::close()` was called.
pub(super) fn ring_close(bell: u64) {
    let Some(control) = CLOSE_BELLS.with(|b| b.borrow().get(&bell).and_then(Weak::upgrade)) else { return };
    apply_event(&control, Event::Shutdown);
}

struct CloseBellGuard(u64);

impl CloseBellGuard {
    fn register(bell: u64, control: &Rc<RefCell<McpControl>>) -> Self {
        CLOSE_BELLS.with(|b| b.borrow_mut().insert(bell, Rc::downgrade(control)));
        Self(bell)
    }
}

impl Drop for CloseBellGuard {
    fn drop(&mut self) { CLOSE_BELLS.with(|b| b.borrow_mut().remove(&self.0)); }
}

/// RAII guard owning one browser `WebSocket`, its bell registration, and its DOM event closures.
/// Always detaches callbacks and closes `CONNECTING` or `OPEN` sockets on every exit path
/// (timeout, error, offline/visibility/sleep interrupt, or shutdown).
struct WsGuard {
    ws: web_sys::WebSocket,
    bell: u64,
    control: Rc<RefCell<McpControl>>,
    _on_open: Closure<dyn FnMut()>,
    _on_close: Closure<dyn FnMut()>,
    _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
}

impl WsGuard {
    fn open(url: &str, events: &Rc<RefCell<Events>>, control: &Rc<RefCell<McpControl>>) -> Option<Self> {
        let ws = web_sys::WebSocket::new(url).ok()?;
        let on_open = {
            let (e, c) = (Rc::clone(events), Rc::clone(control));
            Closure::<dyn FnMut()>::new(move || {
                c.borrow_mut().last_activity = ClockSample::now();
                dispatch(&e, SocketEvent::Open);
            })
        };
        let on_close = {
            let e = Rc::clone(events);
            Closure::<dyn FnMut()>::new(move || dispatch(&e, SocketEvent::Close))
        };
        let on_message = {
            let (e, c) = (Rc::clone(events), Rc::clone(control));
            Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |m: web_sys::MessageEvent| {
                if let Some(text) = m.data().as_string() {
                    c.borrow_mut().last_activity = ClockSample::now();
                    dispatch(&e, SocketEvent::Message(text));
                }
            })
        };
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        ws.set_onerror(Some(on_close.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        let bell = NEXT_BELL.with(|n| n.replace(n.get().wrapping_add(1)));
        BELLS.with(|b| b.borrow_mut().insert(bell, Rc::downgrade(events)));
        {
            let mut ctrl = control.borrow_mut();
            ctrl.socket_events = Some(Rc::downgrade(events));
            ctrl.active_ws = Some(ws.clone());
        }
        Some(Self {
            ws,
            bell,
            control: Rc::clone(control),
            _on_open: on_open,
            _on_close: on_close,
            _on_message: on_message,
        })
    }
}

impl Drop for WsGuard {
    fn drop(&mut self) {
        BELLS.with(|b| b.borrow_mut().remove(&self.bell));
        {
            let mut ctrl = self.control.borrow_mut();
            ctrl.socket_events = None;
            ctrl.active_ws = None;
        }
        close_ws_handle(&self.ws);
    }
}

/// RAII guard for one `POST /api/experimental/client-mcp/token` `AbortController`: unregisters
/// from `McpControl` and aborts any unfinished fetch or unread HTTP response on drop.
struct FetchAbortGuard {
    abort: web_sys::AbortController,
    control: Rc<RefCell<McpControl>>,
    finished: bool,
}

impl FetchAbortGuard {
    fn new(abort: web_sys::AbortController, control: &Rc<RefCell<McpControl>>) -> Self {
        control.borrow_mut().active_abort = Some(abort.clone());
        Self { abort, control: Rc::clone(control), finished: false }
    }
}

impl Drop for FetchAbortGuard {
    fn drop(&mut self) {
        self.control.borrow_mut().active_abort = None;
        if !self.finished {
            self.abort.abort();
        }
    }
}

enum Ticket { Unsupported, LocationNotFound, Failed, Interrupted, Shutdown }
enum StepOutcome { Done, Interrupted, Shutdown }

/// Dials, serves and redials with backoff until the handle closes or the app stops taking calls.
pub(super) fn start(server: Server, options: ClientMcpOptions, calls: CallSink, waker: Waker, shared: Arc<Shared>) {
    drop(spawn_async("web-mcp", async move {
        if is_closed(&shared) {
            waker();
            return;
        }
        let cfg = BackoffConfig {
            reconnect_min: options.reconnect_min,
            reconnect_max: options.reconnect_max,
            unsupported_retry: options.unsupported_retry,
        };
        let control = McpControl::new(cfg, crate::client::http::loopback(&server.base));
        let _close_bell = CloseBellGuard::register(shared.close_bell, &control);
        let _listeners = PageListeners::attach(&control);

        loop {
            if is_closed(&shared) {
                apply_event(&control, Event::Shutdown);
            }
            match lifecycle_state(&control) {
                State::Closed => {
                    lock(&shared.state).conn = Conn::Closed;
                    waker();
                    return;
                }
                State::Offline | State::Suspended => {
                    if !wait_parked(&control, &shared, &waker).await {
                        apply_event(&control, Event::Shutdown);
                    }
                }
                State::DialReady { .. } => {
                    if !transition(&shared, |_| Some(Conn::Dialing), &waker) {
                        apply_event(&control, Event::Shutdown);
                        continue;
                    }
                    apply_event(&control, Event::BeginTokenFetch);
                }
                State::FetchingToken { .. } => match fetch_ticket(&server, &options, &control, &shared).await {
                    Ok(tok) => {
                        apply_event(&control, Event::TokenFetched);
                        if matches!(lifecycle_state(&control), State::Serving { .. }) {
                            let url = format!(
                                "{}&ticket={}",
                                server.client_mcp_url(&options.directory, &options.name),
                                encode_component(&tok),
                            );
                            match serve(&server, &url, &options, &calls, &waker, &shared, &control).await {
                                StepOutcome::Done => apply_event(&control, Event::SocketEnded),
                                StepOutcome::Interrupted => {}
                                StepOutcome::Shutdown => apply_event(&control, Event::Shutdown),
                            }
                        }
                    }
                    Err(Ticket::Unsupported) => apply_event(&control, Event::TokenUnsupported),
                    Err(Ticket::LocationNotFound) => apply_event(&control, Event::Shutdown),
                    Err(Ticket::Failed) => apply_event(&control, Event::TokenFailed),
                    Err(Ticket::Interrupted) => {}
                    Err(Ticket::Shutdown) => apply_event(&control, Event::Shutdown),
                },
                State::Serving { .. } => apply_event(&control, Event::SocketEnded),
                State::Backoff { wait, unsupported, .. } => match wait_backoff(&control, &shared, wait, unsupported, &waker).await {
                    StepOutcome::Done => apply_event(&control, Event::BackoffElapsed),
                    StepOutcome::Interrupted => {}
                    StepOutcome::Shutdown => apply_event(&control, Event::Shutdown),
                },
            }
        }
    }));
}

/// One socket's life: RAII `WsGuard` always detaches callbacks and closes `CONNECTING`/`OPEN`
/// sockets on timeout, error, lifecycle/sleep interrupt, or shutdown.
async fn serve(
    server: &Server,
    url: &str,
    options: &ClientMcpOptions,
    calls: &CallSink,
    waker: &Waker,
    shared: &Shared,
    control: &Rc<RefCell<McpControl>>,
) -> StepOutcome {
    if let Some(exit) = check_serving(shared, control) {
        return exit;
    }
    let events = Rc::new(RefCell::new(Events::default()));
    let Some(guard) = WsGuard::open(url, &events, control) else { return StepOutcome::Done };
    let dialed = ClockSample::now();
    let connect_ms = super::CONNECT_TIMEOUT.as_millis().min(u64::MAX as u128) as u64;
    loop {
        if let Some(exit) = check_serving(shared, control) {
            return exit;
        }
        match socket_state(&events) {
            SocketState::Open | SocketState::Closed => break,
            SocketState::Failed => return StepOutcome::Done,
            SocketState::Connecting => {
                let elapsed = ClockSample::now().elapsed_ms_since(dialed);
                if elapsed >= connect_ms {
                    return StepOutcome::Done;
                }
                wait(&events, Some((connect_ms - elapsed).min(i32::MAX as u64) as i32)).await;
            }
        }
    }
    control.borrow_mut().last_activity = ClockSample::now();
    let (tx, out_rx) = channel();
    let out_tx = Outbox { tx, bell: guard.bell };
    let out = out_tx.clone();
    if !transition(shared, move |_| Some(Conn::Open { out, ready: None, list_changed: true }), waker) {
        return StepOutcome::Shutdown;
    }
    let mut in_flight = 0usize;
    let mut frames = Vec::new();
    loop {
        if let Some(exit) = check_serving(shared, control) {
            return exit;
        }
        while let Ok(reply) = out_rx.try_recv() {
            if guard.ws.send_with_str(&outbound_message(reply, &mut in_flight).to_string()).is_err() {
                return StepOutcome::Done;
            }
        }
        {
            let mut ev = events.borrow_mut();
            if !ev.frames.is_empty() {
                std::mem::swap(&mut frames, &mut ev.frames);
            }
        }
        if !frames.is_empty() {
            control.borrow_mut().last_activity = ClockSample::now();
            for raw in &frames {
                let mut send = |m: &Value| {
                    if guard.ws.send_with_str(&m.to_string()).is_ok() { SendOutcome::Flushed } else { SendOutcome::Failed }
                };
                match handle_frame(server, &mut send, raw, options, calls, waker, shared, &out_tx, &mut in_flight) {
                    FrameAction::Initialized => apply_event(control, Event::SocketInitialized),
                    FrameAction::ReceiverDropped => return StepOutcome::Shutdown,
                    FrameAction::Continue | FrameAction::ToolsQueued(_) | FrameAction::ToolsFlushed => {}
                }
            }
            frames.clear();
        }
        if matches!(socket_state(&events), SocketState::Closed | SocketState::Failed) {
            return StepOutcome::Done;
        }
        // Bounded wake timer so OS suspension while the tab stays visible (firing neither
        // `online` nor `visibilitychange`) is detected via `ClockSample` drift.
        let wait_started = ClockSample::now();
        wait(&events, Some(SLEEP_WATCH_MS)).await;
        let idle_open = events.borrow().frames.is_empty() && socket_state(&events) == SocketState::Open;
        if idle_open {
            let loopback = control.borrow().loopback;
            let (visible, online) = web_sys::window().map_or((true, true), |w| {
                (w.document().is_none_or(|d| !d.hidden()), is_window_online(&w, loopback))
            });
            if ClockSample::now().sleep_detected(wait_started, SLEEP_WATCH_MS as u64, SLEEP_JUMP_MS, visible) {
                apply_event(control, if online { Event::SleepDetected } else { Event::WentOffline });
            }
        }
    }
}

fn check_serving(shared: &Shared, control: &Rc<RefCell<McpControl>>) -> Option<StepOutcome> {
    if is_closed(shared) {
        Some(StepOutcome::Shutdown)
    } else if !matches!(lifecycle_state(control), State::Serving { .. }) {
        Some(StepOutcome::Interrupted)
    } else {
        None
    }
}

#[derive(Clone, Copy)]
enum WakeSlot<'a> { Events(&'a RefCell<Events>), Control(&'a RefCell<McpControl>) }
impl WakeSlot<'_> {
    fn set(self, wake: Option<js_sys::Function>) {
        match self { Self::Events(e) => e.borrow_mut().wake = wake, Self::Control(c) => c.borrow_mut().wake = wake }
    }
}

#[inline(never)]
fn wait_slot(slot: WakeSlot<'_>, ms: Option<i32>) -> BoxFuture<'_, ()> {
    Box::pin(async move {
        let mut handle = None;
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            if let (Some(window), Some(ms)) = (web_sys::window(), ms) {
                handle = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms).ok();
            }
            if ms.is_some() && handle.is_none() { resolve.call0(&JsValue::NULL).ok(); } else { slot.set(Some(resolve)); }
        });
        let clear = ClearTimeout(handle);
        JsFuture::from(promise).await.ok();
        slot.set(None);
        drop(clear);
    })
}

/// Until the socket, outbox, or lifecycle interrupt wakes the task, or `ms` passes.
async fn wait(events: &Rc<RefCell<Events>>, ms: Option<i32>) {
    if !events.borrow().frames.is_empty() { return; }
    wait_slot(WakeSlot::Events(events), ms).await;
}

async fn wait_control(control: &Rc<RefCell<McpControl>>, ms: Option<i32>) {
    wait_slot(WakeSlot::Control(control), ms).await;
}

/// Parks with zero timers while `Offline` or `Suspended`, waking immediately on lifecycle resume
/// (`online`/`pageshow`/`resume`/`visibilitychange`) or `ClientMcp::close()`.
async fn wait_parked(control: &Rc<RefCell<McpControl>>, shared: &Shared, waker: &Waker) -> bool {
    if !transition(shared, |_| Some(Conn::Waiting { unsupported: false }), waker) {
        return false;
    }
    while matches!(lifecycle_state(control), State::Offline | State::Suspended) {
        if is_closed(shared) {
            return false;
        }
        wait_control(control, None).await;
    }
    !is_closed(shared)
}

/// Waits out `delay` with one bounded timer before the next dial; wakes immediately on
/// `online`/`visibilitychange`/`pagehide`/`freeze` or `ClientMcp::close()`.
async fn wait_backoff(
    control: &Rc<RefCell<McpControl>>,
    shared: &Shared,
    delay: Duration,
    unsupported: bool,
    waker: &Waker,
) -> StepOutcome {
    if !transition(shared, |_| Some(Conn::Waiting { unsupported }), waker) {
        return StepOutcome::Shutdown;
    }
    let started = ClockSample::now();
    let total_ms = delay.as_millis().min(u64::MAX as u128) as u64;
    loop {
        if is_closed(shared) {
            return StepOutcome::Shutdown;
        }
        if !matches!(lifecycle_state(control), State::Backoff { .. }) {
            return StepOutcome::Interrupted;
        }
        let elapsed = ClockSample::now().elapsed_ms_since(started);
        if elapsed >= total_ms {
            return StepOutcome::Done;
        }
        wait_control(control, Some((total_ms - elapsed).min(i32::MAX as u64) as i32)).await;
    }
}

/// Marks `promise` handled in the JS engine (CSP-safe, zero leaked closures) so aborting an
/// unawaited or early-exited fetch/body read never logs an unhandled Promise rejection.
fn silence_rejection(promise: &js_sys::Promise) {
    let resolved = js_sys::Promise::resolve(&JsValue::UNDEFINED);
    drop(js_sys::Promise::race(&js_sys::Array::of2(promise, &resolved)));
}

fn check_fetch_active(guard: &FetchAbortGuard, control: &Rc<RefCell<McpControl>>, shared: &Shared) -> Result<(), Ticket> {
    if is_closed(shared) {
        guard.abort.abort();
        return Err(Ticket::Shutdown);
    }
    if !matches!(lifecycle_state(control), State::FetchingToken { .. }) {
        guard.abort.abort();
        return Err(Ticket::Interrupted);
    }
    Ok(())
}

fn remaining_fetch_ms(
    started: ClockSample,
    guard: &FetchAbortGuard,
    control: &Rc<RefCell<McpControl>>,
    shared: &Shared,
) -> Result<u64, Ticket> {
    check_fetch_active(guard, control, shared)?;
    let remaining_ms = TOKEN_FETCH_TIMEOUT_MS.saturating_sub(ClockSample::now().elapsed_ms_since(started));
    if remaining_ms == 0 {
        guard.abort.abort();
        return Err(Ticket::Failed);
    }
    Ok(remaining_ms)
}

/// Awaits one fetch or body-read promise within `TOKEN_FETCH_TIMEOUT_MS`, aborting on
/// timeout, lifecycle interrupt, or shutdown via `Shared::close_bell`.
#[inline(never)]
fn await_abortable<'a>(promise: js_sys::Promise, started: ClockSample, guard: &'a FetchAbortGuard, control: &'a Rc<RefCell<McpControl>>, shared: &'a Shared) -> BoxFuture<'a, Result<JsValue, Ticket>> {
    Box::pin(async move {
        silence_rejection(&promise);
        let remaining_ms = remaining_fetch_ms(started, guard, control, shared)?;
        let timeout_sentinel: JsValue = js_sys::Object::new().into();
        let mut timeout_handle = None;
        let cancel_promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Some(window) = web_sys::window() {
                timeout_handle = window.set_timeout_with_callback_and_timeout_and_arguments_1(
                    &resolve, remaining_ms.min(i32::MAX as u64) as i32, &timeout_sentinel,
                ).ok();
            }
            if timeout_handle.is_none() {
                resolve.call1(&JsValue::NULL, &timeout_sentinel).ok();
            } else {
                control.borrow_mut().wake = Some(resolve);
            }
        });
        let timeout_guard = ClearTimeout(timeout_handle);
        let answer = JsFuture::from(js_sys::Promise::race(&js_sys::Array::of2(&promise, &cancel_promise))).await;
        control.borrow_mut().wake = None;
        drop(timeout_guard);
        check_fetch_active(guard, control, shared)?;
        match answer {
            Ok(val) if !js_sys::Object::is(&val, &timeout_sentinel) => Ok(val),
            _ => { guard.abort.abort(); Err(Ticket::Failed) }
        }
    })
}

/// A one-use ticket for the socket, from `POST /api/experimental/client-mcp/token`, bounded by
/// `TOKEN_FETCH_TIMEOUT_MS` and aborted on timeout, offline/lifecycle interrupt, or shutdown.
async fn fetch_ticket(server: &Server, options: &ClientMcpOptions, control: &Rc<RefCell<McpControl>>, shared: &Shared) -> Result<String, Ticket> {
    let window = web_sys::window().ok_or(Ticket::Failed)?;
    let abort = web_sys::AbortController::new().map_err(|_| Ticket::Failed)?;
    let mut guard = FetchAbortGuard::new(abort, control);
    let started = ClockSample::now();

    let (base, query) = server.base.split_once('?').unwrap_or((server.base.as_str(), ""));
    let mut params: Vec<String> = Vec::new();
    if !query.is_empty() {
        params.push(query.to_owned());
    }
    if !options.directory.is_empty() {
        params.push(format!("location%5Bdirectory%5D={}", encode_component(&options.directory)));
    }
    params.push(format!("name={}", encode_component(&options.name)));
    let init = web_sys::RequestInit::new();
    init.set_method("POST");
    init.set_credentials(web_sys::RequestCredentials::SameOrigin);
    init.set_redirect(web_sys::RequestRedirect::Manual);
    init.set_signal(Some(&guard.abort.signal()));
    let headers = web_sys::Headers::new().map_err(|_| Ticket::Failed)?;
    headers.set("x-opencode-ticket", "1").ok();
    if let Some(auth) = &server.auth {
        headers.set("Authorization", auth).ok();
    }
    init.set_headers(&headers);
    let url = format!("{}/api/experimental/client-mcp/token?{}", base.trim_end_matches('/'), params.join("&"));
    let request = web_sys::Request::new_with_str_and_init(&url, &init).map_err(|_| Ticket::Failed)?;
    remaining_fetch_ms(started, &guard, control, shared)?;
    let response = await_abortable(window.fetch_with_request(&request), started, &guard, control, shared).await?;
    let response = response.dyn_into::<web_sys::Response>().map_err(|_| Ticket::Failed)?;
    let status = response.status();
    if response.type_() == web_sys::ResponseType::Opaqueredirect
        || response.redirected()
        || (300..400).contains(&status)
    {
        crate::servers::probe::note_intercepted(&server.base);
        return Err(Ticket::Failed);
    }
    if matches!(status, 404 | 405 | 501) {
        if status == 404 {
            remaining_fetch_ms(started, &guard, control, shared)?;
            if let Ok(text_promise) = response.text() {
                let text = await_abortable(text_promise, started, &guard, control, shared).await?;
                guard.finished = true;
                if let Some(body) = text.as_string().and_then(|t| serde_json::from_str::<Value>(&t).ok())
                    && body["_tag"].as_str() == Some("LocationNotFoundError")
                {
                    return Err(Ticket::LocationNotFound);
                }
            }
        }
        // Leave `guard.finished = false` when body wasn't read (405/501 or unreadable 404) so
        // `FetchAbortGuard::drop` aborts and releases the unread response stream immediately.
        return Err(Ticket::Unsupported);
    }
    if !response.ok() {
        if matches!(status, 401 | 403) {
            let remaining_ms = remaining_fetch_ms(started, &guard, control, shared)?.min(2_000);
            let _ = crate::client::web::handle_fetch_auth_response(
                server,
                &response,
                false,
                std::time::Duration::from_millis(remaining_ms),
                &guard.abort,
            )
            .await;
        }
        // Leave `guard.finished = false` so `Drop` aborts the unread error body immediately.
        return Err(Ticket::Failed);
    }
    remaining_fetch_ms(started, &guard, control, shared)?;
    let text_promise = response.text().map_err(|_| Ticket::Failed)?;
    let text = await_abortable(text_promise, started, &guard, control, shared).await?;
    guard.finished = true;
    let body: Value = text.as_string().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    body["data"]["ticket"].as_str().or_else(|| body["ticket"].as_str()).map(str::to_owned).ok_or(Ticket::Failed)
}
