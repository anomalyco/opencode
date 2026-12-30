//! The connection in a browser. Requests are `credentials: 'same-origin'` `fetch`es (through `ureq_web`)
//! driven asynchronously via `wasm-bindgen-futures` (plus settled prefetch adoption). The event stream is a streamed
//! `fetch`, read asynchronously, so a quiet stream costs the page nothing. A page may call a
//! server only when the server's CORS rules allow its origin (a local page on `http://localhost:*`
//! or `http://127.0.0.1:*` always).

mod auth;
mod backoff;
mod chunks;
mod lifecycle;
mod machine;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::time::Duration;

use rune_core::Waker;
use rune_core::time::Instant;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

use self::auth::is_html_content_type;
pub(in crate::client) use self::auth::{
    AuthBody, AuthResponse, handle_auth_response, handle_fetch_auth_response,
};
use self::backoff::{
    ClearTimeout, WaitOutcome, parse_retry_after_header, sleep_ms, wait_retry,
    wait_until_resumed, with_idle,
};
use self::chunks::{ChunkOutcome, process_chunk};
pub(in crate::client) use self::lifecycle::{is_window_online, note_window_online};
pub(super) use self::lifecycle::{WebStreamHandle, wake_reconnects};
use self::lifecycle::{
    PageControl, PageListeners, StreamGuard, apply_page_event, current_retry_generation,
    is_closed, is_parked, page_revision,
};
use self::machine::{ClockSample, PageEvent};
use super::sse::FrameAccumulator;
use super::worker::{CONNECT_TIMEOUT, StreamEffect, StreamEvent, StreamState, stream_step};
use super::{Incoming, Server};
use crate::async_task::{BoxFuture, spawn_async};
use crate::servers::probe::{
    PROBE_RETRIES, PROBE_RETRY_DELAY, ProbeResult, ServerInfo, clear_intercepted, note_intercepted,
};
use crate::wire_error::{WireError, WireKind};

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
            ureq_web::start_get(&self.endpoint_url(path), auth.as_slice());
        }
    }

    /// Whether every GET of `paths` was started and its answer is in, so `get`s of them return
    /// at once, outside task work too (`ureq_web::started_in`).
    pub fn gets_in(&self, paths: &[&str]) -> bool {
        let auth = self.auth.as_deref().map(|a| ("Authorization", a));
        let urls: Vec<String> = paths.iter().map(|path| self.endpoint_url(path)).collect();
        ureq_web::started_in(&urls, auth.as_slice())
    }

    /// Drops any started GETs for `paths`, aborting unsettled prefetches so stale reads never
    /// linger across retries while leaving other prefetches (such as `/message`) intact.
    pub fn drop_started_gets(&self, paths: &[&str]) {
        let auth = self.auth.as_deref().map(|a| ("Authorization", a));
        for path in paths {
            ureq_web::drop_started(&self.endpoint_url(path), auth.as_slice());
        }
    }

    /// Drops what [`Server::start_gets`] began that no `get` took up.
    pub fn forget_gets(&self) {
        ureq_web::forget_started();
    }
}

/// Notifies the hosting web page (`window.opencodeAuthConfirmed(base, auth)`) once the matching
/// server confirms credentials so an unverified URL/pairing candidate is promoted to verified storage.
fn notify_page_auth_confirmed(base: &str, auth: Option<&str>) {
    let Some(auth) = auth.filter(|a| !a.is_empty()) else { return };
    let Some(window) = web_sys::window() else { return };
    let Some(cb) = js_sys::Reflect::get(&window, &JsValue::from_str("opencodeAuthConfirmed"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
    else {
        return;
    };
    let _ = cb.call2(&window, &JsValue::from_str(base), &JsValue::from_str(auth));
}

/// The event stream, reopened with backoff after each drop, until `inbox` closes: a task on the
/// page's event loop that waits on the network, never on the main thread.
pub(super) fn read_events(server: &Server, idle: Duration, inbox_tx: &Sender<Incoming>, wake: &Waker) {
    drop(start_events(server, idle, inbox_tx, wake));
}

/// Starts a browser event stream and returns a [`WebStreamHandle`] whose [`WebStreamHandle::close`]
/// wakes parked or retrying tasks immediately so DOM listeners release on hub teardown.
pub(super) fn start_events(server: &Server, idle: Duration, inbox_tx: &Sender<Incoming>, wake: &Waker) -> WebStreamHandle {
    let (handle, id, closed) = WebStreamHandle::new();
    let (server, inbox_tx, wake) = (server.clone(), inbox_tx.clone(), wake.clone());
    drop(spawn_async("web-events", async move {
        if closed.load(Ordering::Acquire) {
            return;
        }
        let loopback = super::http::loopback(&server.base);
        let control = PageControl::new(id, closed, server.clone(), loopback);
        let _listeners = PageListeners::attach(&control);
        let mut state = StreamState::Initial;
        while !matches!(state, StreamState::Closed) && !is_closed(&control) {
            if is_parked(&control) {
                wait_until_resumed(&control).await;
                if is_closed(&control) {
                    stream_step(&mut state, StreamEvent::Closed);
                    return;
                }
                continue;
            }
            let generation = current_retry_generation();
            let revision = page_revision(&control);
            match events(&server, idle, &inbox_tx, &wake, &mut state, &control).await {
                StreamExit::InboxClosed => return,
                StreamExit::LifecycleResync => {
                    if is_closed(&control) {
                        stream_step(&mut state, StreamEvent::Closed);
                        return;
                    }
                    // Deliberate lifecycle resync (foreground resume, bfcache/freeze restore, or
                    // probe takeover): reopen immediately at 0 ms without emitting a false
                    // `Incoming::StreamDown` or paying the reconnect wait.
                    match state {
                        StreamState::Initial | StreamState::Closed => {}
                        StreamState::Open { .. } => {
                            state = StreamState::Reconnecting { attempt: 0, last_error: None };
                        }
                        StreamState::Reconnecting { last_error, .. } => {
                            state = StreamState::Reconnecting { attempt: 0, last_error };
                        }
                        StreamState::AuthReconnecting { last_error, .. } => {
                            state = StreamState::Reconnecting { attempt: 0, last_error: Some(last_error) };
                        }
                        StreamState::Waiting { .. } | StreamState::AuthWaiting { .. } => {
                            stream_step(&mut state, StreamEvent::Woken);
                        }
                    }
                    continue;
                }
                StreamExit::Failed { error, retry_after } => {
                    if is_closed(&control) {
                        stream_step(&mut state, StreamEvent::Closed);
                        return;
                    }
                    let ev = StreamEvent::FailedWithRetryAfter {
                        error,
                        loopback,
                        now: Instant::now(),
                        retry_after,
                    };
                    for effect in stream_step(&mut state, ev) {
                        match effect {
                            StreamEffect::ReportDown { error, wake: _ } => {
                                // Sent and woken on every retry: `EventHub` drains `inbox` inside
                                // `wake`, so skipping `wake` on identical retries would buffer
                                // `StreamDown` while offline (matches `sse_reactor::schedule`).
                                if inbox_tx.send(Incoming::StreamDown(error)).is_err() {
                                    stream_step(&mut state, StreamEvent::Closed);
                                    return;
                                }
                                wake();
                            }
                            StreamEffect::Wait { delay_ms } => {
                                let outcome = wait_retry(&control, delay_ms, generation, revision).await;
                                if is_closed(&control) {
                                    stream_step(&mut state, StreamEvent::Closed);
                                    return;
                                }
                                let ev = match outcome {
                                    WaitOutcome::Elapsed => StreamEvent::WaitElapsed,
                                    WaitOutcome::Interrupted => StreamEvent::Woken,
                                };
                                stream_step(&mut state, ev);
                            }
                            StreamEffect::DeliverHandshake(_) | StreamEffect::DeliverFrame | StreamEffect::RejectHandshake(_) => {}
                        }
                    }
                }
            }
        }
    }));
    handle
}

fn handshake_remaining(started: ClockSample, connect_ms: u64) -> Option<Duration> {
    let rem_ms = connect_ms.saturating_sub(ClockSample::now().elapsed_ms_since(started));
    (rem_ms > 0).then(|| Duration::from_millis(rem_ms))
}

struct StreamFail {
    error: WireError,
    retry_after: Option<Duration>,
}

impl From<WireError> for StreamFail {
    fn from(error: WireError) -> Self {
        Self { error, retry_after: None }
    }
}

/// Outcome of one `/api/event` stream attempt.
enum StreamExit {
    InboxClosed,
    LifecycleResync,
    Failed { error: WireError, retry_after: Option<Duration> },
}

/// One open of `/api/event`: returns [`StreamExit::InboxClosed`] when the inbox closed,
/// [`StreamExit::LifecycleResync`] when `PageControl` deliberately aborted the stream for a
/// lifecycle resync, or [`StreamExit::Failed`] on a real transport/protocol error.
/// Enforces the 2 s `CONNECT_TIMEOUT` deadline from request start until `server.connected` arrives
/// (`packages/client/src/solid/connection.ts:32,81-109`).
async fn events(
    server: &Server,
    idle: Duration,
    inbox: &Sender<Incoming>,
    wake: &Waker,
    state: &mut StreamState,
    control: &Rc<RefCell<PageControl>>,
) -> StreamExit {
    let down = |kind: WireKind| WireError::new("GET", "/api/event", kind);
    let page = |what: &str| down(WireKind::Other(what.to_owned()));
    let abort = match web_sys::AbortController::new() {
        Ok(a) => a,
        Err(_) => return StreamExit::Failed { error: page("no AbortController"), retry_after: None },
    };
    let mut guard = StreamGuard::new(abort, control);
    match events_inner(server, idle, inbox, wake, state, control, &mut guard).await {
        Ok(()) => StreamExit::InboxClosed,
        Err(_) if guard.was_resync_aborted() => StreamExit::LifecycleResync,
        Err(StreamFail { error, retry_after }) => StreamExit::Failed { error, retry_after },
    }
}

fn event_down(kind: WireKind) -> StreamFail {
    StreamFail::from(WireError::new("GET", "/api/event", kind))
}

#[cold]
#[inline(never)]
fn event_page(what: &str) -> StreamFail {
    event_down(WireKind::Other(what.to_owned()))
}

#[inline(never)]
fn response_location(response: &web_sys::Response) -> Option<String> {
    response.headers().get("location").ok().flatten().filter(|l| !l.is_empty())
}

enum EventResponse {
    Ready(web_sys::ReadableStreamDefaultReader),
    AuthChallenge { response: web_sys::Response, status: u16, retry_after: Option<Duration> },
}

#[inline(never)]
fn start_event_fetch(
    server: &Server,
    signal: &web_sys::AbortSignal,
    handshake_started: ClockSample,
    connect_ms: u64,
) -> Result<(js_sys::Promise, Duration), StreamFail> {
    let window = web_sys::window().ok_or_else(|| event_page("no window"))?;
    let init = web_sys::RequestInit::new();
    init.set_method("GET");
    init.set_credentials(web_sys::RequestCredentials::SameOrigin);
    init.set_signal(Some(signal));
    init.set_cache(web_sys::RequestCache::NoStore);
    init.set_redirect(web_sys::RequestRedirect::Manual);
    let headers = web_sys::Headers::new().map_err(|_| event_page("no Headers"))?;
    headers.set("Accept", "text/event-stream").ok();
    if let Some(a) = &server.auth {
        headers.set("Authorization", a).ok();
    }
    init.set_headers(&headers);
    let request = web_sys::Request::new_with_str_and_init(&server.endpoint_url("/api/event"), &init)
        .map_err(|_| event_page("bad request"))?;
    let Some(remaining) = handshake_remaining(handshake_started, connect_ms) else {
        return Err(event_down(WireKind::TimedOut));
    };
    Ok((window.fetch_with_request(&request), remaining))
}

#[inline(never)]
fn inspect_event_response(server: &Server, raw: JsValue) -> Result<EventResponse, StreamFail> {
    let response: web_sys::Response = raw.dyn_into().map_err(|_| event_page("not a response"))?;
    // OpenCode's `/api/event` never redirects; manual redirect mode surfaces cross-origin SSO /
    // captive-portal redirects cleanly as `WireKind::Redirected` (matching native `client::http`).
    if response.type_() == web_sys::ResponseType::Opaqueredirect
        || response.redirected()
        || (300..400).contains(&response.status())
    {
        let status = if response.status() == 0 { 302 } else { response.status() };
        let location = response_location(&response);
        cancel_body(&response);
        note_intercepted(&server.base);
        return Err(event_down(WireKind::Redirected { status, location }));
    }
    if !response.ok() {
        let status = response.status();
        let retry_after = parse_retry_after_header(&response);
        if matches!(status, 401 | 403) {
            return Ok(EventResponse::AuthChallenge { response, status, retry_after });
        }
        return Err(StreamFail {
            error: WireError::new("GET", "/api/event", WireKind::Status { status, tag: None, message: None }),
            retry_after,
        });
    }
    let content_type = response.headers().get("content-type").ok().flatten().unwrap_or_default();
    let event_stream = b"text/event-stream";
    if !content_type.trim_start().as_bytes().get(..event_stream.len()).is_some_and(|head| head.eq_ignore_ascii_case(event_stream)) {
        let what = super::http::kind_of(&content_type, false);
        if what.contains("text/html") {
            note_intercepted(&server.base);
        }
        return Err(event_down(WireKind::NotOpenCode { status: response.status(), what }));
    }
    clear_intercepted(&server.base);
    let reader: web_sys::ReadableStreamDefaultReader =
        response.body().ok_or_else(|| event_page("no body"))?.get_reader().dyn_into().map_err(|_| event_page("no reader"))?;
    Ok(EventResponse::Ready(reader))
}

#[inline(never)]
fn prepare_event_read(
    state: &StreamState,
    idle: Duration,
    handshake_started: ClockSample,
    connect_ms: u64,
    guard: &StreamGuard,
) -> Result<(js_sys::Promise, Duration), StreamFail> {
    let read_timeout = if matches!(state, StreamState::Open { .. }) {
        idle
    } else {
        let Some(remaining) = handshake_remaining(handshake_started, connect_ms) else {
            return Err(event_down(WireKind::TimedOut));
        };
        remaining.min(idle)
    };
    let read_promise = guard.reader().ok_or_else(|| event_page("no reader"))?.read();
    Ok((read_promise, read_timeout))
}

#[inline(never)]
fn decode_event_chunk(chunk: JsValue, control: &Rc<RefCell<PageControl>>) -> Result<js_sys::Uint8Array, StreamFail> {
    if js_sys::Reflect::get(&chunk, &"done".into()).ok().and_then(|d| d.as_bool()).unwrap_or(true) {
        return Err(event_down(WireKind::Dropped("the stream ended".into())));
    }
    apply_page_event(control, PageEvent::Activity { now: ClockSample::now() });
    Ok(js_sys::Reflect::get(&chunk, &"value".into()).map_err(|_| event_page("no event bytes"))?.unchecked_into())
}

async fn events_inner(
    server: &Server,
    idle: Duration,
    inbox: &Sender<Incoming>,
    wake: &Waker,
    state: &mut StreamState,
    control: &Rc<RefCell<PageControl>>,
    guard: &mut StreamGuard,
) -> Result<(), StreamFail> {
    let handshake_started = ClockSample::now();
    let connect_ms = CONNECT_TIMEOUT.as_millis() as u64;
    let (fetch_promise, remaining) =
        start_event_fetch(server, &guard.abort().signal(), handshake_started, connect_ms)?;
    let raw = with_idle(fetch_promise, remaining, guard.abort())
        .await
        .map_err(|e| event_down(e.unwrap_or_else(WireKind::Unreachable)))?;
    let reader = match inspect_event_response(server, raw)? {
        EventResponse::Ready(reader) => reader,
        EventResponse::AuthChallenge { response, status, retry_after } => {
            let auth_timeout = handshake_remaining(handshake_started, connect_ms)
                .unwrap_or(Duration::ZERO)
                .min(Duration::from_secs(2));
            if handle_fetch_auth_response(server, &response, false, auth_timeout, guard.abort()).await {
                return Err(event_down(WireKind::Redirected { status, location: response_location(&response) }));
            }
            return Err(StreamFail {
                error: WireError::new("GET", "/api/event", WireKind::Status { status, tag: None, message: None }),
                retry_after,
            });
        }
    };
    guard.set_reader(reader);
    let mut pending: Vec<u8> = Vec::new();
    let mut scan_from: usize = 0;
    let mut accumulator = FrameAccumulator::new();
    loop {
        let (read_promise, read_timeout) =
            prepare_event_read(state, idle, handshake_started, connect_ms, guard)?;
        let chunk = with_idle(read_promise, read_timeout, guard.abort())
            .await
            .map_err(|e| event_down(e.unwrap_or_else(WireKind::Dropped)))?;
        let data = decode_event_chunk(chunk, control)?;
        if let ChunkOutcome::InboxClosed = process_chunk(
            &data, &mut pending, &mut scan_from, &mut accumulator, state, inbox, wake, guard, control,
        ).await? {
            return Ok(());
        }
        if !matches!(state, StreamState::Open { .. }) && handshake_remaining(handshake_started, connect_ms).is_none() {
            return Err(event_down(WireKind::TimedOut));
        }
    }
}

/// Response deduplication TTL for `/api/info` probes (`packages/app/src/runtime/server/health.ts:32-36,161-178`).
const INFO_CACHE_TTL: Duration = Duration::from_millis(750);
/// Hard upper bound for one shared `/api/info` fetch on `wasm32`.
const INFO_FETCH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, PartialEq, Eq, Hash)]
struct InfoKey { base: String, auth: Option<String> }

impl InfoKey {
    fn of(server: &Server) -> Self { Self { base: server.base.trim_end_matches('/').to_owned(), auth: server.auth.clone() } }
}

type InfoOutcome = Rc<RefCell<Option<(ProbeResult, Option<u32>)>>>;
type ProbeFreshOutcome = (ProbeResult, Option<u32>, bool);

/// Explicit single-flight + 750 ms cache state for one server's `/api/info` probe.
enum InfoSlot {
    InFlight { done: js_sys::Promise, outcome: InfoOutcome },
    Cached { result: ProbeResult, pid: Option<u32>, expires_at: Instant },
}

enum InfoAttempt { Settled(ProbeResult, Option<u32>), TransportError }

thread_local! {
    static INFO_CACHE: RefCell<HashMap<InfoKey, InfoSlot>> = RefCell::new(HashMap::new());
}

struct ClearAbort { signal: web_sys::AbortSignal, cb: Option<Closure<dyn FnMut()>> }

impl Drop for ClearAbort {
    fn drop(&mut self) {
        if let Some(cb) = self.cb.take() {
            self.signal.remove_event_listener_with_callback("abort", cb.as_ref().unchecked_ref()).ok();
        }
    }
}

/// Cache policy for [`probe_info_cached`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbePolicy {
    /// Reuse a fresh (< 750 ms) cached answer or coalesce onto an in-flight probe.
    Cached,
    /// Bypass any pre-existing cached/in-flight entry (e.g. after a newer network-tier change)
    /// and verify the current network path directly, refreshing the cache on completion.
    Fresh,
}

enum InfoLookup { Hit(ProbeResult, Option<u32>), Wait(js_sys::Promise, InfoOutcome) }

#[inline(never)]
fn finish_info_probe(key: InfoKey, outcome: &InfoOutcome, result: ProbeResult, pid: Option<u32>, resolve: Option<js_sys::Function>) {
    *outcome.borrow_mut() = Some((result.clone(), pid));
    INFO_CACHE.with(|cache| {
        cache.borrow_mut().insert(key, InfoSlot::Cached { result, pid, expires_at: Instant::now() + INFO_CACHE_TTL });
    });
    if let Some(resolve) = resolve { resolve.call0(&JsValue::NULL).ok(); }
}

#[inline(never)]
fn lookup_or_start_info_probe(server: &Server, timeout: Duration, policy: ProbePolicy) -> InfoLookup {
    let key = InfoKey::of(server);
    let now = Instant::now();
    let launch = INFO_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if policy == ProbePolicy::Cached
            && let Some(slot) = map.get(&key)
        {
            match slot {
                InfoSlot::Cached { result, pid, expires_at } if now < *expires_at => {
                    return Err(InfoLookup::Hit(result.clone(), *pid));
                }
                InfoSlot::InFlight { done, outcome } => {
                    return Err(InfoLookup::Wait(done.clone(), Rc::clone(outcome)));
                }
                InfoSlot::Cached { .. } => {}
            }
        }
        if map.len() > 8 {
            map.retain(|_, slot| match slot {
                InfoSlot::InFlight { .. } => true,
                InfoSlot::Cached { expires_at, .. } => now < *expires_at,
            });
        }
        let outcome: InfoOutcome = Rc::new(RefCell::new(None));
        let mut resolve_fn: Option<js_sys::Function> = None;
        let done = js_sys::Promise::new(&mut |resolve, _| { resolve_fn = Some(resolve); });
        map.insert(key.clone(), InfoSlot::InFlight { done: done.clone(), outcome: Rc::clone(&outcome) });
        Ok((done, outcome, server.clone(), key, timeout.max(INFO_FETCH_TIMEOUT), resolve_fn))
    });
    let (done, outcome, server_owned, key_task, fetch_timeout, resolve_fn) = match launch {
        Ok(launch) => launch,
        Err(lookup) => return lookup,
    };
    let outcome_task = Rc::clone(&outcome);
    drop(spawn_async("web-info-probe", async move {
        let (result, pid) = fetch_info_with_retries(&server_owned, fetch_timeout).await;
        finish_info_probe(key_task, &outcome_task, result, pid, resolve_fn);
    }));
    InfoLookup::Wait(done, outcome)
}

/// Like [`probe_info_cached`], also returning `true` only when the answer came from a completed
/// network fetch rather than the 750 ms cache.
pub async fn probe_info_fresh(
    server: &Server,
    timeout: Duration,
    policy: ProbePolicy,
    caller_abort: Option<&web_sys::AbortController>,
) -> (ProbeResult, Option<u32>, bool) {
    probe_info_fresh_boxed(server, timeout, policy, caller_abort).await
}

#[inline(never)]
fn probe_info_fresh_boxed<'a>(
    server: &'a Server,
    timeout: Duration,
    policy: ProbePolicy,
    caller_abort: Option<&'a web_sys::AbortController>,
) -> BoxFuture<'a, ProbeFreshOutcome> {
    Box::pin(async move {
        if caller_abort.is_some_and(|a| a.signal().aborted()) {
            return (ProbeResult::Unreachable, None, false);
        }
        match lookup_or_start_info_probe(server, timeout, policy) {
            InfoLookup::Hit(result, pid) => (result, pid, false),
            InfoLookup::Wait(done, outcome) => {
                if wait_probe_promise(done, timeout, caller_abort).await {
                    outcome.borrow().clone().map_or((ProbeResult::Unreachable, None, false), |(r, p)| (r, p, true))
                } else {
                    (ProbeResult::Unreachable, None, false)
                }
            }
        }
    })
}

/// Single-flight + 750 ms cached `GET /api/info` probe shared by `lifecycle.rs` resume probes and
/// `servers::health` polls (`packages/app/src/runtime/server/health.ts:32-36,161-178`), so
/// concurrent or millisecond-apart callers coalesce onto a single network request.
pub async fn probe_info_cached(
    server: &Server,
    timeout: Duration,
    policy: ProbePolicy,
    caller_abort: Option<&web_sys::AbortController>,
) -> (ProbeResult, Option<u32>) {
    let (result, pid, _) = probe_info_fresh_boxed(server, timeout, policy, caller_abort).await;
    (result, pid)
}

/// Forgets `server`'s cached `/api/info` answer so its next probe asks the network again.
pub fn forget_cached_info(server: &Server) {
    let key = InfoKey::of(server);
    INFO_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if matches!(map.get(&key), Some(InfoSlot::Cached { .. })) {
            map.remove(&key);
        }
    });
}

pub(super) async fn probe_info_ok(server: &Server, timeout: Duration, policy: ProbePolicy, abort: &web_sys::AbortController) -> bool {
    matches!(probe_info_cached(server, timeout, policy, Some(abort)).await.0, ProbeResult::Healthy { .. })
}

async fn wait_probe_promise(done: js_sys::Promise, timeout: Duration, caller_abort: Option<&web_sys::AbortController>) -> bool {
    if caller_abort.is_some_and(|a| a.signal().aborted()) {
        return false;
    }
    let mut timer_handle = None;
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    let timer = js_sys::Promise::new(&mut |resolve, _| {
        timer_handle = web_sys::window().and_then(|w| {
            w.set_timeout_with_callback_and_timeout_and_arguments_1(&resolve, ms, &JsValue::from_str("timeout")).ok()
        });
        if timer_handle.is_none() {
            resolve.call1(&JsValue::NULL, &JsValue::from_str("timeout")).ok();
        }
    });
    let _clear = ClearTimeout(timer_handle);

    let candidates = js_sys::Array::of2(&done, &timer);
    let _clear_abort = caller_abort.map(|ctrl| {
        let signal = ctrl.signal();
        let mut cb_slot: Option<Closure<dyn FnMut()>> = None;
        let abort_promise = js_sys::Promise::new(&mut |resolve, _| {
            if signal.aborted() {
                resolve.call1(&JsValue::NULL, &JsValue::from_str("abort")).ok();
                return;
            }
            let cb = Closure::<dyn FnMut()>::new(move || { resolve.call1(&JsValue::NULL, &JsValue::from_str("abort")).ok(); });
            signal.add_event_listener_with_callback("abort", cb.as_ref().unchecked_ref()).ok();
            cb_slot = Some(cb);
        });
        candidates.push(&abort_promise);
        ClearAbort { signal, cb: cb_slot }
    });

    let answer = JsFuture::from(js_sys::Promise::race(&candidates)).await;
    matches!(answer, Ok(v) if v.is_undefined() || v.is_null())
}

async fn fetch_info_with_retries(server: &Server, timeout: Duration) -> (ProbeResult, Option<u32>) {
    let deadline = Instant::now() + timeout;
    let mut count = 0u32;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return (ProbeResult::Unreachable, None);
        }
        match fetch_info_once(server, remaining).await {
            InfoAttempt::Settled(res, pid) => return (res, pid),
            InfoAttempt::TransportError if count < PROBE_RETRIES => {
                count += 1;
                let wait = PROBE_RETRY_DELAY * count;
                if Instant::now() + wait >= deadline {
                    return (ProbeResult::Unreachable, None);
                }
                sleep_ms(wait).await;
            }
            InfoAttempt::TransportError => return (ProbeResult::Unreachable, None),
        }
    }
}

fn cancel_body(resp: &web_sys::Response) {
    if let Some(body) = resp.body() {
        let cancel = body.cancel();
        drop(spawn_async("web-cancel-body", async move {
            JsFuture::from(cancel).await.ok();
        }));
    }
}

enum InfoResponse {
    Settled(ProbeResult, Option<u32>),
    AuthChallenge(web_sys::Response),
    ReadText(js_sys::Promise, Duration),
}

#[inline(never)]
fn start_info_fetch(
    server: &Server,
    timeout: Duration,
) -> Option<(Instant, web_sys::AbortController, js_sys::Promise)> {
    let deadline = Instant::now() + timeout;
    let (Some(window), Ok(abort), Ok(headers)) = (web_sys::window(), web_sys::AbortController::new(), web_sys::Headers::new()) else {
        return None;
    };
    if let Some(auth) = &server.auth {
        headers.set("Authorization", auth).ok();
    }
    let init = web_sys::RequestInit::new();
    init.set_method("GET");
    init.set_credentials(web_sys::RequestCredentials::SameOrigin);
    init.set_signal(Some(&abort.signal()));
    init.set_cache(web_sys::RequestCache::NoStore);
    init.set_redirect(web_sys::RequestRedirect::Manual);
    init.set_headers(&headers);
    let url = server.endpoint_url("/api/info");
    let request = web_sys::Request::new_with_str_and_init(&url, &init).ok()?;
    let promise = window.fetch_with_request(&request);
    Some((deadline, abort, promise))
}

#[inline(never)]
fn inspect_info_response(server: &Server, raw: JsValue, deadline: Instant) -> InfoResponse {
    let Ok(resp) = raw.dyn_into::<web_sys::Response>() else {
        return InfoResponse::Settled(ProbeResult::Unreachable, None);
    };
    if resp.type_() == web_sys::ResponseType::Opaqueredirect
        || resp.redirected()
        || (300..400).contains(&resp.status())
    {
        cancel_body(&resp);
        note_intercepted(&server.base);
        return InfoResponse::Settled(ProbeResult::Unauthorized, None);
    }
    if matches!(resp.status(), 401 | 403) {
        return InfoResponse::AuthChallenge(resp);
    }
    // Require a non-HTML response on `200 OK` so a captive-portal or SSO HTML login page surfaces
    // as intercepted/unauthorized instead of silently looking unreachable.
    let content_type = resp.headers().get("content-type").ok().flatten().unwrap_or_default();
    if resp.ok() && is_html_content_type(&content_type) {
        cancel_body(&resp);
        note_intercepted(&server.base);
        return InfoResponse::Settled(ProbeResult::Unauthorized, None);
    }
    let is_json = content_type.as_bytes().windows(4).any(|w| w.eq_ignore_ascii_case(b"json"));
    let remaining = deadline.saturating_duration_since(Instant::now());
    if !resp.ok() || !is_json || remaining.is_zero() {
        cancel_body(&resp);
        return InfoResponse::Settled(ProbeResult::Unreachable, None);
    }
    match resp.text() {
        Ok(promise) => InfoResponse::ReadText(promise, remaining),
        Err(_) => InfoResponse::Settled(ProbeResult::Unreachable, None),
    }
}

#[inline(never)]
fn decode_info_body(server: &Server, text_val: JsValue) -> InfoAttempt {
    let Some(text) = text_val.as_string() else {
        return InfoAttempt::Settled(ProbeResult::Unreachable, None);
    };
    let (result, pid) = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| ServerInfo::from_json(&v))
        .map(|info| {
            clear_intercepted(&server.base);
            notify_page_auth_confirmed(&server.base, server.auth.as_deref());
            let pid = info.pid.and_then(|p| u32::try_from(p).ok());
            (info.into_healthy(), pid)
        })
        .unwrap_or((ProbeResult::Unreachable, None));
    InfoAttempt::Settled(result, pid)
}

async fn fetch_info_once(server: &Server, timeout: Duration) -> InfoAttempt {
    let unreach = || InfoAttempt::Settled(ProbeResult::Unreachable, None);
    let Some((deadline, abort, promise)) = start_info_fetch(server, timeout) else {
        return unreach();
    };
    let resp = match with_idle(promise, timeout, &abort).await {
        Ok(v) => v,
        Err(Ok(_)) => return unreach(),
        Err(Err(_)) => return InfoAttempt::TransportError,
    };
    let (text_promise, remaining) = match inspect_info_response(server, resp, deadline) {
        InfoResponse::Settled(res, pid) => return InfoAttempt::Settled(res, pid),
        InfoResponse::AuthChallenge(resp) => {
            let remaining = deadline.saturating_duration_since(Instant::now());
            handle_fetch_auth_response(server, &resp, true, remaining, &abort).await;
            return InfoAttempt::Settled(ProbeResult::Unauthorized, None);
        }
        InfoResponse::ReadText(promise, remaining) => (promise, remaining),
    };
    let text_val = match with_idle(text_promise, remaining, &abort).await {
        Ok(v) => v,
        Err(Ok(_)) => return unreach(),
        Err(Err(_)) => return InfoAttempt::TransportError,
    };
    decode_info_body(server, text_val)
}
