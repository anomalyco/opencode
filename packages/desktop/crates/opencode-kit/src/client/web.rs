//! The connection in a browser. Requests are `credentials: 'same-origin'` `fetch`es (through `ureq_web`)
//! driven asynchronously via `wasm-bindgen-futures` (plus settled prefetch adoption). The event stream is a streamed
//! `fetch`, read asynchronously, so a quiet stream costs the page nothing. A page may call a
//! server only when the server's CORS rules allow its origin (a local page on `http://localhost:*`
//! or `http://127.0.0.1:*` always).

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

use self::backoff::{
    ClearTimeout, WaitOutcome, parse_retry_after_header, sleep_ms, wait_retry,
    wait_until_resumed, with_idle,
};
use self::chunks::{ChunkOutcome, process_chunk};
pub(super) use self::lifecycle::{WebStreamHandle, wake_reconnects};
use self::lifecycle::{
    PageControl, PageListeners, StreamGuard, apply_page_event, current_retry_generation,
    is_closed, is_parked, page_revision,
};
use self::machine::{ClockSample, PageEvent};
use super::sse::FrameAccumulator;
use super::worker::{CONNECT_TIMEOUT, StreamEffect, StreamEvent, StreamState, stream_step};
use super::{Incoming, Server};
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

/// Notifies the hosting web page (`window.opencodeAuthRejected(base, auth)`) on a confirmed
/// runtime credential refusal so the page clears the matching rejected token and legacy cookies
/// without waiting for manual sign-out (while ignoring stale responses for a different credential).
fn notify_page_auth_rejected(base: &str, auth: Option<&str>) {
    let Some(window) = web_sys::window() else { return };
    let Some(cb) = js_sys::Reflect::get(&window, &JsValue::from_str("opencodeAuthRejected"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
    else {
        return;
    };
    let _ = cb.call2(&window, &JsValue::from_str(base), &JsValue::from_str(auth.unwrap_or("")));
}

/// Centralized runtime page-auth refusal handler shared across authenticated `wasm32` response
/// paths (HTTP `exchange_with_limit`, uploads, SSE `/api/event`, `/api/info`, and client-MCP
/// ticket requests).
///
/// - `401` (or `403` directly from `/api/info`) is a confirmed server credential refusal and
///   notifies the page immediately.
/// - `403` from any other endpoint may be an operation-specific `ForbiddenError` (for example an
///   invalid MCP ticket request): confirm the exact same `(base, auth)` against `/api/info`
///   (`ProbePolicy::Fresh`) before clearing stored credentials so endpoint-specific denials stay
///   local. (`fetch_info_once` notifies only on confirmed HTTP `401`/`403`, not on captive-portal
///   redirects.)
pub(super) fn handle_auth_status(server: &Server, status: u16, from_info: bool) {
    if status == 401 || (status == 403 && from_info) {
        notify_page_auth_rejected(&server.base, server.auth.as_deref());
        return;
    }
    if status != 403 {
        return;
    }
    let server = server.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let _ = probe_info_cached(&server, INFO_FETCH_TIMEOUT, ProbePolicy::Fresh, None).await;
    });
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
    wasm_bindgen_futures::spawn_local(async move {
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
    });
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

async fn events_inner(
    server: &Server,
    idle: Duration,
    inbox: &Sender<Incoming>,
    wake: &Waker,
    state: &mut StreamState,
    control: &Rc<RefCell<PageControl>>,
    guard: &mut StreamGuard,
) -> Result<(), StreamFail> {
    let down = |kind: WireKind| StreamFail::from(WireError::new("GET", "/api/event", kind));
    let page = |what: &str| down(WireKind::Other(what.to_owned()));
    let window = web_sys::window().ok_or_else(|| page("no window"))?;
    let handshake_started = ClockSample::now();
    let connect_ms = CONNECT_TIMEOUT.as_millis() as u64;
    let init = web_sys::RequestInit::new();
    init.set_method("GET");
    init.set_credentials(web_sys::RequestCredentials::SameOrigin);
    init.set_signal(Some(&guard.abort().signal()));
    init.set_cache(web_sys::RequestCache::NoStore);
    init.set_redirect(web_sys::RequestRedirect::Manual);
    let headers = web_sys::Headers::new().map_err(|_| page("no Headers"))?;
    headers.set("Accept", "text/event-stream").ok();
    if let Some(a) = &server.auth {
        headers.set("Authorization", a).ok();
    }
    init.set_headers(&headers);
    let request = web_sys::Request::new_with_str_and_init(&server.endpoint_url("/api/event"), &init).map_err(|_| page("bad request"))?;
    let Some(remaining) = handshake_remaining(handshake_started, connect_ms) else {
        return Err(down(WireKind::TimedOut));
    };
    let response = with_idle(window.fetch_with_request(&request), remaining, guard.abort())
        .await
        .map_err(|e| down(e.unwrap_or_else(WireKind::Unreachable)))?;
    let response: web_sys::Response = response.dyn_into().map_err(|_| page("not a response"))?;
    // OpenCode's `/api/event` never redirects; manual redirect mode surfaces cross-origin SSO /
    // captive-portal redirects cleanly as `WireKind::Redirected` (matching native `client::http`).
    if response.type_() == web_sys::ResponseType::Opaqueredirect || (300..400).contains(&response.status()) {
        let status = if response.status() == 0 { 302 } else { response.status() };
        let location = response.headers().get("location").ok().flatten().filter(|l| !l.is_empty());
        note_intercepted(&server.base);
        return Err(down(WireKind::Redirected { status, location }));
    }
    if !response.ok() {
        let status = response.status();
        if matches!(status, 401 | 403) {
            handle_auth_status(server, status, false);
        }
        let retry_after = parse_retry_after_header(&response);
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
        return Err(down(WireKind::NotOpenCode { status: response.status(), what }));
    }
    clear_intercepted(&server.base);
    let reader: web_sys::ReadableStreamDefaultReader =
        response.body().ok_or_else(|| page("no body"))?.get_reader().dyn_into().map_err(|_| page("no reader"))?;
    guard.set_reader(reader);
    let mut pending: Vec<u8> = Vec::new();
    let mut scan_from: usize = 0;
    let mut accumulator = FrameAccumulator::new();
    loop {
        let read_timeout = if matches!(state, StreamState::Open { .. }) {
            idle
        } else {
            let Some(remaining) = handshake_remaining(handshake_started, connect_ms) else {
                return Err(down(WireKind::TimedOut));
            };
            remaining.min(idle)
        };
        let read_promise = guard.reader().ok_or_else(|| page("no reader"))?.read();
        let chunk = with_idle(read_promise, read_timeout, guard.abort())
            .await
            .map_err(|e| down(e.unwrap_or_else(WireKind::Dropped)))?;
        if js_sys::Reflect::get(&chunk, &"done".into()).ok().and_then(|d| d.as_bool()).unwrap_or(true) {
            return Err(down(WireKind::Dropped("the stream ended".into())));
        }
        apply_page_event(control, PageEvent::Activity { now: ClockSample::now() });
        let data: js_sys::Uint8Array = js_sys::Reflect::get(&chunk, &"value".into()).map_err(|_| page("no event bytes"))?.unchecked_into();
        if let ChunkOutcome::InboxClosed = process_chunk(
            &data,
            &mut pending,
            &mut scan_from,
            &mut accumulator,
            state,
            inbox,
            wake,
            guard,
            control,
        )
        .await?
        {
            return Ok(());
        }
        if !matches!(state, StreamState::Open { .. }) && handshake_remaining(handshake_started, connect_ms).is_none() {
            return Err(down(WireKind::TimedOut));
        }
    }
}

/// Response deduplication TTL for `/api/info` probes (`packages/app/src/runtime/server/health.ts:32-36,161-178`).
const INFO_CACHE_TTL: Duration = Duration::from_millis(750);
/// Hard upper bound for one shared `/api/info` fetch on `wasm32`.
const INFO_FETCH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, PartialEq, Eq, Hash)]
struct InfoKey {
    base: String,
    auth: Option<String>,
}

impl InfoKey {
    fn of(server: &Server) -> Self {
        Self { base: server.base.trim_end_matches('/').to_owned(), auth: server.auth.clone() }
    }
}

/// Explicit single-flight + 750 ms cache state for one server's `/api/info` probe.
enum InfoSlot {
    InFlight {
        done: js_sys::Promise,
        outcome: Rc<RefCell<Option<(ProbeResult, Option<u32>)>>>,
    },
    Cached {
        result: ProbeResult,
        pid: Option<u32>,
        expires_at: Instant,
    },
}

enum InfoAttempt {
    Settled(ProbeResult, Option<u32>),
    TransportError,
}

thread_local! {
    static INFO_CACHE: RefCell<HashMap<InfoKey, InfoSlot>> = RefCell::new(HashMap::new());
}

struct ClearAbort {
    signal: web_sys::AbortSignal,
    cb: Option<Closure<dyn FnMut()>>,
}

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

/// Single-flight + 750 ms cached `GET /api/info` probe shared by `lifecycle.rs` resume probes and
/// `servers::health` polls (`packages/app/src/runtime/server/health.ts:32-36,161-178`), so
/// concurrent or millisecond-apart callers coalesce onto a single network request.
pub async fn probe_info_cached(
    server: &Server,
    timeout: Duration,
    policy: ProbePolicy,
    caller_abort: Option<&web_sys::AbortController>,
) -> (ProbeResult, Option<u32>) {
    if caller_abort.is_some_and(|a| a.signal().aborted()) {
        return (ProbeResult::Unreachable, None);
    }
    let key = InfoKey::of(server);
    let now = Instant::now();
    type InfoOutcome = Rc<RefCell<Option<(ProbeResult, Option<u32>)>>>;
    type InfoLaunch = (Server, InfoKey, Duration, Option<js_sys::Function>);
    enum Lookup {
        Hit(ProbeResult, Option<u32>),
        Wait(js_sys::Promise, InfoOutcome, Option<InfoLaunch>),
    }
    let lookup = INFO_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if policy == ProbePolicy::Cached
            && let Some(slot) = map.get(&key)
        {
            match slot {
                InfoSlot::Cached { result, pid, expires_at } if now < *expires_at => {
                    return Lookup::Hit(result.clone(), *pid);
                }
                InfoSlot::InFlight { done, outcome } => {
                    return Lookup::Wait(done.clone(), Rc::clone(outcome), None);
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
        let outcome: Rc<RefCell<Option<(ProbeResult, Option<u32>)>>> = Rc::new(RefCell::new(None));
        let mut resolve_fn: Option<js_sys::Function> = None;
        let done = js_sys::Promise::new(&mut |resolve, _| {
            resolve_fn = Some(resolve);
        });
        map.insert(key.clone(), InfoSlot::InFlight { done: done.clone(), outcome: Rc::clone(&outcome) });
        Lookup::Wait(done, outcome, Some((server.clone(), key, timeout.max(INFO_FETCH_TIMEOUT), resolve_fn)))
    });

    match lookup {
        Lookup::Hit(result, pid) => (result, pid),
        Lookup::Wait(done, outcome, launch) => {
            if let Some((server_owned, key_task, fetch_timeout, resolve_fn)) = launch {
                let outcome_task = Rc::clone(&outcome);
                wasm_bindgen_futures::spawn_local(async move {
                    let (result, pid) = fetch_info_with_retries(&server_owned, fetch_timeout).await;
                    *outcome_task.borrow_mut() = Some((result.clone(), pid));
                    INFO_CACHE.with(|cache| {
                        cache.borrow_mut().insert(
                            key_task,
                            InfoSlot::Cached { result, pid, expires_at: Instant::now() + INFO_CACHE_TTL },
                        );
                    });
                    if let Some(resolve) = resolve_fn {
                        resolve.call0(&JsValue::NULL).ok();
                    }
                });
            }
            if wait_probe_promise(done, timeout, caller_abort).await {
                outcome.borrow().clone().unwrap_or((ProbeResult::Unreachable, None))
            } else {
                (ProbeResult::Unreachable, None)
            }
        }
    }
}

pub(super) async fn probe_info_ok(server: &Server, timeout: Duration, policy: ProbePolicy, abort: &web_sys::AbortController) -> bool {
    matches!(probe_info_cached(server, timeout, policy, Some(abort)).await.0, ProbeResult::Healthy { .. })
}

async fn wait_probe_promise(
    done: js_sys::Promise,
    timeout: Duration,
    caller_abort: Option<&web_sys::AbortController>,
) -> bool {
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
            let cb = Closure::<dyn FnMut()>::new(move || {
                resolve.call1(&JsValue::NULL, &JsValue::from_str("abort")).ok();
            });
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
        wasm_bindgen_futures::spawn_local(async move {
            JsFuture::from(cancel).await.ok();
        });
    }
}

async fn fetch_info_once(server: &Server, timeout: Duration) -> InfoAttempt {
    let unreach = || InfoAttempt::Settled(ProbeResult::Unreachable, None);
    let deadline = Instant::now() + timeout;
    let (Some(window), Ok(abort), Ok(headers)) = (web_sys::window(), web_sys::AbortController::new(), web_sys::Headers::new()) else {
        return unreach();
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
    let Ok(request) = web_sys::Request::new_with_str_and_init(&url, &init) else { return unreach() };
    let resp = match with_idle(window.fetch_with_request(&request), timeout, &abort).await {
        Ok(v) => v,
        Err(Ok(_)) => return unreach(),
        Err(Err(_)) => return InfoAttempt::TransportError,
    };
    let Ok(resp) = resp.dyn_into::<web_sys::Response>() else { return unreach() };
    if resp.type_() == web_sys::ResponseType::Opaqueredirect
        || resp.redirected()
        || (300..400).contains(&resp.status())
    {
        cancel_body(&resp);
        note_intercepted(&server.base);
        return InfoAttempt::Settled(ProbeResult::Unauthorized, None);
    }
    // Require a non-HTML response before treating `401`/`403` as an OpenCode credential refusal
    // or `200 OK` as a server response so proxy/captive-portal HTML login walls surface as
    // intercepted without discarding the saved OpenCode server token.
    let content_type = resp.headers().get("content-type").ok().flatten().unwrap_or_default();
    let is_html = content_type
        .split(';')
        .next()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("text/html"));
    if is_html && (resp.ok() || matches!(resp.status(), 401 | 403)) {
        cancel_body(&resp);
        note_intercepted(&server.base);
        return InfoAttempt::Settled(ProbeResult::Unauthorized, None);
    }
    if matches!(resp.status(), 401 | 403) {
        let status = resp.status();
        cancel_body(&resp);
        clear_intercepted(&server.base);
        handle_auth_status(server, status, true);
        return InfoAttempt::Settled(ProbeResult::Unauthorized, None);
    }
    let is_json = content_type.as_bytes().windows(4).any(|w| w.eq_ignore_ascii_case(b"json"));
    let remaining = deadline.saturating_duration_since(Instant::now());
    if !resp.ok() || !is_json || remaining.is_zero() {
        cancel_body(&resp);
        return unreach();
    }
    let Ok(text_promise) = resp.text() else { return unreach() };
    let text_val = match with_idle(text_promise, remaining, &abort).await {
        Ok(v) => v,
        Err(Ok(_)) => return unreach(),
        Err(Err(_)) => return InfoAttempt::TransportError,
    };
    let Some(text) = text_val.as_string() else { return unreach() };
    let (result, pid) = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| ServerInfo::from_json(&v))
        .map(|info| {
            clear_intercepted(&server.base);
            notify_page_auth_confirmed(&server.base, server.auth.as_deref());
            let pid = info.pid.and_then(|p| u32::try_from(p).ok());
            (ProbeResult::Healthy { version: Some(info.version), hostname: info.hostname.filter(|h| !h.is_empty()) }, pid)
        })
        .unwrap_or((ProbeResult::Unreachable, None));
    InfoAttempt::Settled(result, pid)
}
