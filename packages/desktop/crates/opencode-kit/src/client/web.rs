//! The connection in a browser. Requests are `fetch`es (through `ureq_web`) on `rune_core::task` fibers
//! with synchronous `XMLHttpRequest` fallback outside task work. The event stream is a streamed
//! `fetch`, read asynchronously, so a quiet stream costs the page nothing. A page may call a
//! server only when the server's CORS rules allow its origin (a local page on `http://localhost:*`
//! or `http://127.0.0.1:*` always).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

use rune_core::Waker;
use rune_core::time::Instant;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

use super::sse::{FRAME_LIMIT, FrameAccumulator, FrameOutcome};
use super::worker::{CONNECT_TIMEOUT, Handshake, StreamEffect, StreamEvent, StreamState, stream_step};
use super::{Incoming, Server};
use crate::wire_error::{WireError, WireKind};

/// Official `resumeThreshold = 20_000` (`packages/client/src/solid/connection.ts:36-38,219-240`):
/// returning to the foreground after at least 20 s without stream activity forces a resync.
const RESUME_IDLE_MS: u64 = 20_000;

impl Server {
    /// A browser can't open a socket to ask; the first request says.
    pub fn reachable(&self) -> bool {
        true
    }

    /// Starts GETs of `paths` now, all at once, for this server's `get`s from task work to take
    /// up (`ureq_web::start_get`): a page's reads otherwise go one after another.
    pub fn start_gets(&self, paths: &[&str]) {
        let auth = self.auth.as_deref().map(|a| ("Authorization", a));
        for path in paths {
            ureq_web::start_get(&format!("{}{path}", self.base), auth.as_slice());
        }
    }

    /// Whether every GET of `paths` was started and its answer is in, so `get`s of them return
    /// at once, outside task work too (`ureq_web::started_in`).
    pub fn gets_in(&self, paths: &[&str]) -> bool {
        let auth = self.auth.as_deref().map(|a| ("Authorization", a));
        let urls: Vec<String> = paths.iter().map(|path| format!("{}{path}", self.base)).collect();
        ureq_web::started_in(&urls, auth.as_slice())
    }

    /// Drops what [`Server::start_gets`] began that no `get` took up.
    pub fn forget_gets(&self) {
        ureq_web::forget_started();
    }
}

static RETRY: AtomicU64 = AtomicU64::new(0);

pub(super) fn wake_reconnects() {
    RETRY.fetch_add(1, Ordering::Relaxed);
}

/// Browser page lifecycle state for one event stream (`packages/client/src/solid/connection.ts:219-240`).
enum PageState {
    /// Tab is visible; `last_activity` is the last wire activity (or stream open/resume).
    Foreground { last_activity: Instant },
    /// Tab is hidden (`visibilitychange`); `last_activity` is the last wire activity.
    Background { last_activity: Instant },
    /// Page entered `pagehide` (bfcache or unload); stream is suspended until `pageshow`.
    /// `wake`, when present, resolves the parked [`wait_until_resumed`] future.
    Suspended { wake: Option<js_sys::Function> },
}

enum PageEvent {
    Activity { now: Instant },
    VisibilityChanged { visible: bool, now: Instant },
    Online { now: Instant },
    PageHide,
    PageShow { now: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageEffect {
    None,
    /// Wake any sleeping retry without disturbing an active stream.
    Wake,
    /// Abort any active stream (connecting or connected) and stay parked until `pageshow`.
    Suspend,
    /// Abort an already-connected stream (leaving an in-flight handshake alone, matching
    /// official `resync()` in `packages/client/src/solid/connection.ts`) and wake retries.
    Resync,
}

fn page_step(state: &mut PageState, event: PageEvent) -> (PageEffect, Option<js_sys::Function>) {
    let threshold = Duration::from_millis(RESUME_IDLE_MS);
    let prev = std::mem::replace(state, PageState::Suspended { wake: None });
    match (prev, event) {
        (PageState::Foreground { .. }, PageEvent::Activity { now }) => {
            *state = PageState::Foreground { last_activity: now };
            (PageEffect::None, None)
        }
        (PageState::Background { .. }, PageEvent::Activity { now }) => {
            *state = PageState::Background { last_activity: now };
            (PageEffect::None, None)
        }
        (PageState::Suspended { wake }, PageEvent::Activity { .. }) => {
            *state = PageState::Suspended { wake };
            (PageEffect::None, None)
        }

        (PageState::Suspended { wake }, PageEvent::PageHide) => {
            *state = PageState::Suspended { wake };
            (PageEffect::Suspend, None)
        }
        (_, PageEvent::PageHide) => {
            *state = PageState::Suspended { wake: None };
            (PageEffect::Suspend, None)
        }
        (PageState::Suspended { wake }, PageEvent::PageShow { now }) => {
            *state = PageState::Foreground { last_activity: now };
            (PageEffect::Resync, wake)
        }
        (PageState::Foreground { .. } | PageState::Background { .. }, PageEvent::PageShow { now }) => {
            *state = PageState::Foreground { last_activity: now };
            (PageEffect::Wake, None)
        }
        (PageState::Foreground { last_activity }, PageEvent::VisibilityChanged { visible: false, .. }) => {
            *state = PageState::Background { last_activity };
            (PageEffect::None, None)
        }
        (PageState::Background { last_activity }, PageEvent::VisibilityChanged { visible: true, now }) => {
            let stale = now.duration_since(last_activity) >= threshold;
            *state = PageState::Foreground { last_activity: now };
            (if stale { PageEffect::Resync } else { PageEffect::Wake }, None)
        }
        (PageState::Suspended { wake }, PageEvent::VisibilityChanged { visible: true, now }) => {
            *state = PageState::Foreground { last_activity: now };
            (PageEffect::Resync, wake)
        }
        (prev, PageEvent::VisibilityChanged { .. }) => {
            *state = prev;
            (PageEffect::None, None)
        }

        (PageState::Suspended { wake }, PageEvent::Online { .. }) => {
            *state = PageState::Suspended { wake };
            (PageEffect::None, None)
        }
        (PageState::Background { .. }, PageEvent::Online { now }) => {
            *state = PageState::Background { last_activity: now };
            (PageEffect::Resync, None)
        }
        (PageState::Foreground { .. }, PageEvent::Online { now }) => {
            *state = PageState::Foreground { last_activity: now };
            (PageEffect::Resync, None)
        }
    }
}

/// Phase of the current `/api/event` attempt registered with [`PageControl`].
enum ActiveStream {
    /// Opening HTTP connection / awaiting `server.connected` handshake.
    Connecting { token: u64, abort: web_sys::AbortController },
    /// `server.connected` received; stream is live.
    Connected { token: u64, abort: web_sys::AbortController },
}

impl ActiveStream {
    fn token(&self) -> u64 {
        match self {
            Self::Connecting { token, .. } | Self::Connected { token, .. } => *token,
        }
    }

    fn into_abort(self) -> web_sys::AbortController {
        match self {
            Self::Connecting { abort, .. } | Self::Connected { abort, .. } => abort,
        }
    }
}

struct PageControl {
    state: PageState,
    active: Option<ActiveStream>,
    next_token: u64,
    /// Bumped on `Wake`, `Suspend`, or `Resync` to interrupt retry sleeps immediately.
    revision: u64,
}

fn apply_page_event(control: &Rc<RefCell<PageControl>>, event: PageEvent) {
    let (effect, abort, wake) = {
        let mut ctrl = control.borrow_mut();
        let (effect, wake) = page_step(&mut ctrl.state, event);
        match effect {
            PageEffect::None => (effect, None, wake),
            PageEffect::Wake => {
                ctrl.revision = ctrl.revision.wrapping_add(1);
                (effect, None, wake)
            }
            PageEffect::Suspend => {
                ctrl.revision = ctrl.revision.wrapping_add(1);
                let abort = ctrl.active.take().map(ActiveStream::into_abort);
                (effect, abort, wake)
            }
            PageEffect::Resync => {
                ctrl.revision = ctrl.revision.wrapping_add(1);
                let abort = match ctrl.active.take() {
                    Some(ActiveStream::Connected { abort, .. }) => Some(abort),
                    other => {
                        ctrl.active = other;
                        None
                    }
                };
                (effect, abort, wake)
            }
        }
    };
    if matches!(effect, PageEffect::Wake | PageEffect::Resync) {
        wake_reconnects();
    }
    if let Some(abort) = abort {
        abort.abort();
    }
    if let Some(wake) = wake {
        wake.call0(&JsValue::NULL).ok();
    }
}

fn is_suspended(control: &Rc<RefCell<PageControl>>) -> bool {
    matches!(control.borrow().state, PageState::Suspended { .. })
}

fn page_revision(control: &Rc<RefCell<PageControl>>) -> u64 {
    control.borrow().revision
}

/// Registers `pagehide`, `pageshow`, `online`, and `visibilitychange` listeners and removes them
/// automatically when the event-stream task exits (`packages/client/src/solid/connection.ts:219-240`).
struct PageListeners {
    window: web_sys::Window,
    document: Option<web_sys::Document>,
    on_pagehide: Closure<dyn FnMut()>,
    on_pageshow: Closure<dyn FnMut()>,
    on_online: Closure<dyn FnMut()>,
    on_visibility: Option<Closure<dyn FnMut()>>,
}

impl PageListeners {
    fn attach(control: &Rc<RefCell<PageControl>>) -> Option<Self> {
        let window = web_sys::window()?;
        let document = window.document();

        let on_pagehide = {
            let c = Rc::clone(control);
            Closure::<dyn FnMut()>::new(move || apply_page_event(&c, PageEvent::PageHide))
        };
        let on_pageshow = {
            let c = Rc::clone(control);
            Closure::<dyn FnMut()>::new(move || apply_page_event(&c, PageEvent::PageShow { now: Instant::now() }))
        };
        let on_online = {
            let c = Rc::clone(control);
            Closure::<dyn FnMut()>::new(move || apply_page_event(&c, PageEvent::Online { now: Instant::now() }))
        };
        window.add_event_listener_with_callback("pagehide", on_pagehide.as_ref().unchecked_ref()).ok();
        window.add_event_listener_with_callback("pageshow", on_pageshow.as_ref().unchecked_ref()).ok();
        window.add_event_listener_with_callback("online", on_online.as_ref().unchecked_ref()).ok();

        let on_visibility = document.as_ref().map(|doc| {
            let c = Rc::clone(control);
            let d = doc.clone();
            let cb = Closure::<dyn FnMut()>::new(move || {
                apply_page_event(&c, PageEvent::VisibilityChanged { visible: !d.hidden(), now: Instant::now() });
            });
            doc.add_event_listener_with_callback("visibilitychange", cb.as_ref().unchecked_ref()).ok();
            cb
        });

        Some(Self { window, document, on_pagehide, on_pageshow, on_online, on_visibility })
    }
}

impl Drop for PageListeners {
    fn drop(&mut self) {
        self.window.remove_event_listener_with_callback("pagehide", self.on_pagehide.as_ref().unchecked_ref()).ok();
        self.window.remove_event_listener_with_callback("pageshow", self.on_pageshow.as_ref().unchecked_ref()).ok();
        self.window.remove_event_listener_with_callback("online", self.on_online.as_ref().unchecked_ref()).ok();
        if let (Some(doc), Some(cb)) = (&self.document, &self.on_visibility) {
            doc.remove_event_listener_with_callback("visibilitychange", cb.as_ref().unchecked_ref()).ok();
        }
    }
}

/// Ensures `reader.cancel()` (if acquired) and `abort.abort()` run on every exit path of `events`.
struct StreamGuard {
    abort: web_sys::AbortController,
    reader: Option<web_sys::ReadableStreamDefaultReader>,
    control: Rc<RefCell<PageControl>>,
    token: u64,
}

impl StreamGuard {
    fn new(abort: web_sys::AbortController, control: &Rc<RefCell<PageControl>>) -> Self {
        let token = {
            let mut ctrl = control.borrow_mut();
            ctrl.next_token = ctrl.next_token.wrapping_add(1);
            let token = ctrl.next_token;
            ctrl.active = Some(ActiveStream::Connecting { token, abort: abort.clone() });
            token
        };
        Self { abort, reader: None, control: Rc::clone(control), token }
    }

    fn set_reader(&mut self, reader: web_sys::ReadableStreamDefaultReader) {
        self.reader = Some(reader);
    }

    fn mark_connected(&self) {
        let mut ctrl = self.control.borrow_mut();
        if matches!(ctrl.active.as_ref(), Some(ActiveStream::Connecting { token, .. }) if *token == self.token) {
            ctrl.active = Some(ActiveStream::Connected { token: self.token, abort: self.abort.clone() });
        }
    }

    fn abort(&self) -> &web_sys::AbortController {
        &self.abort
    }

    fn reader(&self) -> Option<&web_sys::ReadableStreamDefaultReader> {
        self.reader.as_ref()
    }
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        {
            let mut ctrl = self.control.borrow_mut();
            if ctrl.active.as_ref().is_some_and(|a| a.token() == self.token) {
                ctrl.active = None;
            }
        }
        if let Some(reader) = self.reader.take() {
            let cancel = reader.cancel();
            wasm_bindgen_futures::spawn_local(async move {
                JsFuture::from(cancel).await.ok();
            });
        }
        self.abort.abort();
    }
}

async fn wait_until_resumed(control: &Rc<RefCell<PageControl>>) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let mut ctrl = control.borrow_mut();
        if let PageState::Suspended { wake } = &mut ctrl.state {
            *wake = Some(resolve);
        } else {
            resolve.call0(&JsValue::NULL).ok();
        }
    });
    JsFuture::from(promise).await.ok();
}

/// The event stream, reopened with backoff after each drop, until `inbox` closes: a task on the
/// page's event loop that waits on the network, never on the main thread.
pub(super) fn read_events(server: &Server, idle: Duration, inbox_tx: &Sender<Incoming>, wake: &Waker) {
    let (server, inbox_tx, wake) = (server.clone(), inbox_tx.clone(), wake.clone());
    wasm_bindgen_futures::spawn_local(async move {
        let initial_page = match web_sys::window().and_then(|w| w.document()) {
            Some(doc) if doc.hidden() => PageState::Background { last_activity: Instant::now() },
            _ => PageState::Foreground { last_activity: Instant::now() },
        };
        let control = Rc::new(RefCell::new(PageControl {
            state: initial_page,
            active: None,
            next_token: 0,
            revision: 0,
        }));
        let _listeners = PageListeners::attach(&control);
        let mut state = StreamState::Initial;
        while !matches!(state, StreamState::Closed) {
            if is_suspended(&control) {
                wait_until_resumed(&control).await;
                continue;
            }
            let generation = RETRY.load(Ordering::Relaxed);
            let revision = page_revision(&control);
            match events(&server, idle, &inbox_tx, &wake, &mut state, &control).await {
                Ok(()) => return,
                Err(e) => {
                    let loopback = super::http::loopback(&server.base);
                    for effect in stream_step(&mut state, StreamEvent::Failed { error: e, loopback, now: Instant::now() }) {
                        match effect {
                            StreamEffect::ReportDown { error, wake: news } => {
                                if inbox_tx.send(Incoming::StreamDown(error)).is_err() {
                                    stream_step(&mut state, StreamEvent::Closed);
                                    return;
                                }
                                if news {
                                    wake();
                                }
                            }
                            StreamEffect::Wait { delay_ms } => {
                                if is_suspended(&control) {
                                    wait_until_resumed(&control).await;
                                } else {
                                    // Official `reconnectDelay = 1_000` (150..1000 ms on loopback),
                                    // interruptible by `wake_reconnects` or page lifecycle resync.
                                    let until = Instant::now() + Duration::from_millis(delay_ms);
                                    while Instant::now() < until
                                        && RETRY.load(Ordering::Relaxed) == generation
                                        && page_revision(&control) == revision
                                        && !is_suspended(&control)
                                    {
                                        let rem = until.saturating_duration_since(Instant::now());
                                        sleep(rem.min(Duration::from_millis(100))).await;
                                    }
                                    if is_suspended(&control) {
                                        wait_until_resumed(&control).await;
                                    }
                                }
                                stream_step(&mut state, StreamEvent::WaitElapsed);
                            }
                            StreamEffect::DeliverHandshake(_) | StreamEffect::DeliverFrame | StreamEffect::RejectHandshake(_) => {}
                        }
                    }
                }
            }
        }
    });
}

/// One open of `/api/event`: `Ok` when the inbox closed, else why the stream ended.
/// Enforces the 2 s `CONNECT_TIMEOUT` deadline from request start until `server.connected` arrives
/// (`packages/client/src/solid/connection.ts:32,81-109`).
async fn events(
    server: &Server,
    idle: Duration,
    inbox: &Sender<Incoming>,
    wake: &Waker,
    state: &mut StreamState,
    control: &Rc<RefCell<PageControl>>,
) -> Result<(), WireError> {
    let down = |kind: WireKind| WireError::new("GET", "/api/event", kind);
    let page = |what: &str| down(WireKind::Other(what.to_owned()));
    let window = web_sys::window().ok_or_else(|| page("no window"))?;
    let handshake_deadline = Instant::now() + CONNECT_TIMEOUT;
    let abort = web_sys::AbortController::new().map_err(|_| page("no AbortController"))?;
    let mut guard = StreamGuard::new(abort, control);
    let init = web_sys::RequestInit::new();
    init.set_method("GET");
    init.set_signal(Some(&guard.abort().signal()));
    let headers = web_sys::Headers::new().map_err(|_| page("no Headers"))?;
    headers.set("Accept", "text/event-stream").ok();
    if let Some(a) = &server.auth {
        headers.set("Authorization", a).ok();
    }
    init.set_headers(&headers);
    let request = web_sys::Request::new_with_str_and_init(&format!("{}/api/event", server.base), &init).map_err(|_| page("bad request"))?;
    let remaining = handshake_deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(down(WireKind::TimedOut));
    }
    let response = with_idle(window.fetch_with_request(&request), remaining, guard.abort())
        .await
        .map_err(|e| down(e.unwrap_or_else(WireKind::Unreachable)))?;
    let response: web_sys::Response = response.dyn_into().map_err(|_| page("not a response"))?;
    if !response.ok() {
        return Err(down(WireKind::Status { status: response.status(), tag: None, message: None }));
    }
    let content_type = response.headers().get("content-type").ok().flatten().unwrap_or_default();
    if !content_type.trim_start().to_ascii_lowercase().starts_with("text/event-stream") {
        let what = super::http::kind_of(&content_type, false);
        return Err(down(WireKind::NotOpenCode { status: response.status(), what }));
    }
    let reader: web_sys::ReadableStreamDefaultReader =
        response.body().ok_or_else(|| page("no body"))?.get_reader().dyn_into().map_err(|_| page("no reader"))?;
    guard.set_reader(reader);
    let mut pending: Vec<u8> = Vec::new();
    let mut accumulator = FrameAccumulator::new();
    loop {
        let read_timeout = if matches!(state, StreamState::Open { .. }) {
            idle
        } else {
            let remaining = handshake_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(down(WireKind::TimedOut));
            }
            remaining.min(idle)
        };
        let read_promise = guard.reader().ok_or_else(|| page("no reader"))?.read();
        let chunk = with_idle(read_promise, read_timeout, guard.abort())
            .await
            .map_err(|e| down(e.unwrap_or_else(WireKind::Dropped)))?;
        if js_sys::Reflect::get(&chunk, &"done".into()).ok().and_then(|d| d.as_bool()).unwrap_or(true) {
            return Err(down(WireKind::Dropped("the stream ended".into())));
        }
        apply_page_event(control, PageEvent::Activity { now: Instant::now() });
        let data: js_sys::Uint8Array = js_sys::Reflect::get(&chunk, &"value".into()).map_err(|_| page("no event bytes"))?.unchecked_into();
        if pending.len() + data.length() as usize > FRAME_LIMIT {
            return Err(down(WireKind::TooLarge { limit: FRAME_LIMIT as u64, length: None }));
        }
        let bytes = data.to_vec();
        pending.extend_from_slice(&bytes);
        let mut woke = false;
        while let Some(end) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let message = match accumulator.step(line.trim_end_matches(['\n', '\r'])) {
                FrameOutcome::None => continue,
                FrameOutcome::Event(event) => event,
                FrameOutcome::Error(err) => return Err(err),
            };
            let connected = matches!(&message, Incoming::Event { ty, .. } if ty == "server.connected");
            let mut pending_frame = Some(message);
            for effect in stream_step(state, StreamEvent::Frame { connected, now: Instant::now() }) {
                match effect {
                    StreamEffect::DeliverHandshake(h) => {
                        guard.mark_connected();
                        let msg = match h {
                            Handshake::Opened => Incoming::Opened,
                            Handshake::Reconnected => Incoming::Reconnected,
                        };
                        if inbox.send(msg).is_err() {
                            stream_step(state, StreamEvent::Closed);
                            return Ok(());
                        }
                        woke = true;
                    }
                    StreamEffect::DeliverFrame => {
                        if let Some(msg) = pending_frame.take() {
                            if inbox.send(msg).is_err() {
                                stream_step(state, StreamEvent::Closed);
                                return Ok(());
                            }
                            woke = true;
                        }
                    }
                    StreamEffect::RejectHandshake(err) => return Err(err),
                    _ => {}
                }
            }
        }
        if woke {
            wake();
        }
        if !matches!(state, StreamState::Open { .. }) && Instant::now() >= handshake_deadline {
            return Err(down(WireKind::TimedOut));
        }
    }
}

struct ClearTimeout(Option<i32>);

impl Drop for ClearTimeout {
    fn drop(&mut self) {
        if let (Some(window), Some(h)) = (web_sys::window(), self.0) {
            window.clear_timeout_with_handle(h);
        }
    }
}

/// `promise`, or a timeout (aborting the request) after `idle` without an answer: `Ok(TimedOut)`;
/// `Err` is what the browser said when the promise failed, for the caller to type.
async fn with_idle(promise: js_sys::Promise, idle: Duration, abort: &web_sys::AbortController) -> Result<JsValue, Result<WireKind, String>> {
    let mut handle = None;
    let ms = idle.as_millis().min(i32::MAX as u128) as i32;
    let timer = js_sys::Promise::new(&mut |resolve, _| {
        handle = web_sys::window().and_then(|w| w.set_timeout_with_callback_and_timeout_and_arguments_1(&resolve, ms, &JsValue::from_str("idle")).ok());
    });
    let _clear = ClearTimeout(handle);
    let raced = js_sys::Promise::race(&js_sys::Array::of2(&promise, &timer));
    let answer = JsFuture::from(raced).await;
    match answer {
        Ok(v) if v.as_string().as_deref() == Some("idle") => {
            abort.abort();
            Err(Ok(WireKind::TimedOut))
        }
        Ok(v) => Ok(v),
        Err(e) => {
            abort.abort();
            Err(Err(e.as_string().or_else(|| js_sys::Reflect::get(&e, &"message".into()).ok().and_then(|m| m.as_string())).unwrap_or_else(|| "connection failed".into())))
        }
    }
}

async fn sleep(wait: Duration) {
    let mut handle = None;
    let ms = wait.as_millis().min(i32::MAX as u128) as i32;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        handle = web_sys::window().and_then(|w| w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms).ok());
    });
    let _clear = ClearTimeout(handle);
    JsFuture::from(promise).await.ok();
}
