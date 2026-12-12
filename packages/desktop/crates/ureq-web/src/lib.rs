//! The part of ureq's API the app and its crates use, over a page's `fetch` or synchronous
//! `XMLHttpRequest`, so the same request code runs natively and in a browser (a file names it
//! `ureq` on the web: `#[cfg(target_arch = "wasm32")] use ureq_web as ureq;`). The app requests
//! from `rune_core::task` work: a `fetch` the work waits on without holding the page, honoring
//! global timeouts via `AbortController`. The synchronous `XMLHttpRequest` fallback outside task
//! work has no time limit, and the whole body arrives before the call returns.

#![cfg(target_arch = "wasm32")]
#![forbid(unsafe_code)]

mod abort;

use std::cell::{Cell, RefCell};
use std::fmt;
use std::io::{Cursor, Read};
use std::marker::PhantomData;
use std::time::Duration;

pub use abort::{abort_tag, abort_tag_prefix, with_abort_tag};
pub use http;
use rune_core::time::Instant;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

/// A request's failure, worded as ureq words it, so callers' checks on the text read the same.
#[derive(Debug)]
pub enum Error {
    /// The server answered with this status (only when statuses count as errors).
    StatusCode(u16),
    /// No answer in time (request aborted by its `AbortController` timer).
    Timeout(Timeout),
    /// The response body exceeded the configured byte limit.
    BodyExceedsLimit(u64),
    /// The browser couldn't make the request: no server, or CORS refused the page's origin.
    Io(String),
}

#[derive(Debug, Clone, Copy)]
pub struct Timeout;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::StatusCode(n) => write!(f, "http status: {n}"),
            Error::Timeout(_) => write!(f, "timeout: global"),
            Error::BodyExceedsLimit(limit) => write!(f, "body exceeds limit: {limit}"),
            Error::Io(e) => write!(f, "io: {e}"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Default)]
pub struct Agent {
    status_errors: bool,
    timeout: Option<Duration>,
    max_redirects: Option<u32>,
}

pub struct Config {
    status_errors: bool,
    timeout: Option<Duration>,
    max_redirects: Option<u32>,
}

/// ureq's per-method `Agent` shorthands (`agent.get(url)`, ...).
macro_rules! methods {
    ($($name:ident($method:literal) -> $body:ident),* $(,)?) => {
        $(pub fn $name(&self, url: impl AsRef<str>) -> RequestBuilder<$body> {
            self.request($method, url)
        })*
    };
}

impl Agent {
    pub fn config_builder() -> Config {
        Config { status_errors: true, timeout: None, max_redirects: None }
    }
    methods! {
        get("GET") -> WithoutBody, head("HEAD") -> WithoutBody, delete("DELETE") -> WithoutBody,
        post("POST") -> WithBody, put("PUT") -> WithBody, patch("PATCH") -> WithBody,
    }
    /// Sends a request built with `http`'s builder, as `ureq::Agent::run` does.
    pub fn run<B: AsSendBody>(&self, request: http::Request<B>) -> Result<Response, Error> {
        let (parts, body) = request.into_parts();
        let bytes = body.into_bytes().map_err(|e| Error::Io(e.to_string()))?;
        let headers: Vec<(&str, &str)> = parts.headers.iter().filter_map(|(k, v)| Some((k.as_str(), v.to_str().ok()?))).collect();
        let opts = FetchOpts { timeout: self.timeout, manual_redirect: self.max_redirects == Some(0) };
        call(parts.method.as_str(), &parts.uri.to_string(), &headers, (!bytes.is_empty()).then_some(bytes.as_slice()), self.status_errors, opts)
    }

    fn request<B>(&self, method: &'static str, url: impl AsRef<str>) -> RequestBuilder<B> {
        RequestBuilder { method, url: url.as_ref().to_owned(), headers: Vec::new(), status_errors: self.status_errors, timeout: self.timeout, max_redirects: self.max_redirects, body: PhantomData }
    }
}

/// ureq `Config` setters a page has no say in, accepted and ignored.
macro_rules! ignored_settings {
    ($($name:ident($ty:ty)),* $(,)?) => {
        $(pub fn $name(self, _: $ty) -> Self {
            self
        })*
    };
}

impl Config {
    pub fn timeout_global(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }
    pub fn http_status_as_error(mut self, on: bool) -> Self {
        self.status_errors = on;
        self
    }
    pub fn max_redirects(mut self, max: u32) -> Self {
        self.max_redirects = Some(max);
        self
    }
    // Settings the browser owns: connect/read timeouts, HTTPS enforcement, proxy, and connections.
    ignored_settings! {
        timeout_connect(Option<Duration>), timeout_per_read(Option<Duration>), https_only(bool),
        proxy(Option<Proxy>), max_idle_age(Duration)
    }
    pub fn build(self) -> Self {
        self
    }
}

/// ureq's proxy setting, which a page has no say in.
pub struct Proxy;

/// A request's own settings (`RequestBuilder::config`), overriding the agent's global timeout.
pub struct RequestConfig<B>(RequestBuilder<B>);

impl<B> RequestConfig<B> {
    pub fn timeout_global(mut self, timeout: Option<Duration>) -> Self {
        self.0.timeout = timeout;
        self
    }
    pub fn max_redirects(mut self, max: u32) -> Self {
        self.0.max_redirects = Some(max);
        self
    }
    pub fn build(self) -> RequestBuilder<B> {
        self.0
    }
}

impl From<Config> for Agent {
    fn from(config: Config) -> Agent {
        Agent { status_errors: config.status_errors, timeout: config.timeout, max_redirects: config.max_redirects }
    }
}

/// `ureq::get`: a GET on a default agent.
pub fn get(url: impl AsRef<str>) -> RequestBuilder<WithoutBody> {
    Agent::from(Agent::config_builder()).get(url)
}

#[derive(Clone, Copy, Default)]
struct FetchOpts {
    timeout: Option<Duration>,
    manual_redirect: bool,
}

fn call(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, status_errors: bool, opts: FetchOpts) -> Result<Response, Error> {
    let (status, list, bytes) = request_with_timeout(method, url, headers, body, opts)?;
    if status_errors && status >= 400 {
        return Err(Error::StatusCode(status));
    }
    let mut headers = http::HeaderMap::new();
    for (k, v) in list {
        if let (Ok(k), Ok(v)) = (http::HeaderName::from_bytes(k.as_bytes()), http::HeaderValue::from_str(&v)) {
            headers.append(k, v);
        }
    }
    Ok(Response { status: http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::OK), headers, body: Body(bytes) })
}

pub struct WithBody;
pub struct WithoutBody;

pub struct RequestBuilder<B> {
    method: &'static str,
    url: String,
    headers: Vec<(String, String)>,
    status_errors: bool,
    timeout: Option<Duration>,
    max_redirects: Option<u32>,
    body: PhantomData<B>,
}

impl<B> RequestBuilder<B> {
    pub fn header(mut self, name: impl AsRef<str>, value: impl AsRef<str>) -> Self {
        self.headers.push((name.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }

    pub fn config(self) -> RequestConfig<B> {
        RequestConfig(self)
    }

    fn run(self, body: Option<&[u8]>) -> Result<Response, Error> {
        let headers: Vec<(&str, &str)> = self.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let opts = FetchOpts { timeout: self.timeout, manual_redirect: self.max_redirects == Some(0) };
        call(self.method, &self.url, &headers, body, self.status_errors, opts)
    }
}

impl RequestBuilder<WithoutBody> {
    pub fn call(self) -> Result<Response, Error> {
        self.run(None)
    }
    pub fn force_send_body(self) -> RequestBuilder<WithBody> {
        RequestBuilder { method: self.method, url: self.url, headers: self.headers, status_errors: self.status_errors, timeout: self.timeout, max_redirects: self.max_redirects, body: PhantomData }
    }
}

impl RequestBuilder<WithBody> {
    pub fn send(self, body: impl AsSendBody) -> Result<Response, Error> {
        let bytes = body.into_bytes().map_err(|e| Error::Io(e.to_string()))?;
        self.run(Some(&bytes))
    }
}

/// What `send` takes: bytes, or a reader read to its end first.
pub trait AsSendBody {
    fn into_bytes(self) -> std::io::Result<Vec<u8>>;
}

/// `AsSendBody` for in-memory bodies: `$v` is the body, `$bytes` its bytes.
impl AsSendBody for () {
    fn into_bytes(self) -> std::io::Result<Vec<u8>> {
        Ok(Vec::new())
    }
}

macro_rules! send_body {
    ($([$($generics:tt)*] $ty:ty => |$v:ident| $bytes:expr;)*) => {
        $(impl<$($generics)*> AsSendBody for $ty {
            fn into_bytes(self) -> std::io::Result<Vec<u8>> {
                let $v = self;
                Ok($bytes)
            }
        })*
    };
}

send_body! {
    [] String => |body| body.into_bytes();
    [] Vec<u8> => |body| body;
    [] &str => |body| body.as_bytes().to_vec();
    [] &[u8] => |body| body.to_vec();
    [const N: usize] &[u8; N] => |body| body.to_vec();
    [] &Vec<u8> => |body| body.clone();
}

impl AsSendBody for SendBody<'_> {
    fn into_bytes(self) -> std::io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.0.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

pub struct SendBody<'a>(&'a mut dyn Read);

impl<'a> SendBody<'a> {
    pub fn from_reader(reader: &'a mut dyn Read) -> SendBody<'a> {
        SendBody(reader)
    }
}

pub struct Response {
    status: http::StatusCode,
    headers: http::HeaderMap,
    body: Body,
}

impl Response {
    pub fn status(&self) -> http::StatusCode {
        self.status
    }
    pub fn headers(&self) -> &http::HeaderMap {
        &self.headers
    }
    pub fn body_mut(&mut self) -> &mut Body {
        &mut self.body
    }
    pub fn into_body(self) -> Body {
        self.body
    }
}

pub struct Body(Vec<u8>);

impl Body {
    pub fn read_to_string(&mut self) -> Result<String, Error> {
        String::from_utf8(std::mem::take(&mut self.0)).map_err(|e| Error::Io(e.to_string()))
    }
    pub fn read_to_vec(&mut self) -> Result<Vec<u8>, Error> {
        Ok(std::mem::take(&mut self.0))
    }
    pub fn with_config(&mut self) -> BodyConfig<'_> {
        BodyConfig { body: self, limit: u64::MAX }
    }
    pub fn into_reader(self) -> impl Read {
        Cursor::new(self.0)
    }
    pub fn as_reader(&mut self) -> impl Read + '_ {
        Cursor::new(std::mem::take(&mut self.0))
    }
}

pub struct BodyConfig<'a> {
    body: &'a mut Body,
    limit: u64,
}

impl BodyConfig<'_> {
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = limit;
        self
    }
    pub fn read_to_string(self) -> Result<String, Error> {
        self.check()?;
        self.body.read_to_string()
    }
    pub fn read_to_vec(self) -> Result<Vec<u8>, Error> {
        self.check()?;
        self.body.read_to_vec()
    }
    fn check(&self) -> Result<(), Error> {
        let within = self.body.0.len() as u64 <= self.limit;
        within.then_some(()).ok_or(Error::BodyExceedsLimit(self.limit))
    }
}

const CONN_FAILED: &str = "connection failed: the browser couldn't reach the server";

/// Makes an HTTP request, returning the status code, lowercased response headers, and body bytes,
/// or why the browser couldn't ask (no server there, or CORS refuses this page's origin). From task
/// work (`rune_core::task` fibers) it's a `fetch` the work waits on while the page draws and takes
/// input; anywhere else a synchronous `XMLHttpRequest` holds the page until the answer comes.
pub fn request_with_headers(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Result<(u16, Vec<(String, String)>, Vec<u8>), String> {
    request_with_timeout(method, url, headers, body, FetchOpts::default()).map_err(|e| match e {
        Error::Io(msg) => msg,
        other => other.to_string(),
    })
}

fn request_with_timeout(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, opts: FetchOpts) -> Result<(u16, Vec<(String, String)>, Vec<u8>), Error> {
    let failed = |_| Error::Io(CONN_FAILED.to_owned());
    if let Some(answer) = fetch(method, url, headers, body, opts) {
        return answer;
    }
    // A synchronous XHR cannot stop at a body budget. File and transcript reads must run
    // on the fetching task (or take an already-finished prefetch), never block a UI handler.
    let path = url.split('?').next().unwrap_or(url);
    if path.contains("/api/fs/read/") || path.contains("/api/session/") && path.contains("/message") {
        return Err(Error::Io("response requires a streamed read".into()));
    }
    let xhr = send(method, url, headers, body).map_err(failed)?;
    let status = xhr.status().map_err(failed)?;
    if status == 0 {
        return Err(failed(JsValue::NULL));
    }
    let raw = xhr.get_all_response_headers().unwrap_or_default();
    let list = raw.lines().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned())).collect();
    Ok((status, list, body_bytes(&xhr)))
}

/// A GET [`start_get`] began, for the next GET of `url` with `auth` from task work to take up.
/// `entry` is `{ promise, done }`: the promise resolves to `{ status, headers, body }` once the
/// whole answer is in, and `done` then holds it, so a later read takes it without waiting (the
/// page's first reads, asked before the module loaded, are usually in before its first frame).
struct Started {
    url: String,
    /// Its `Authorization`, empty for none.
    auth: String,
    at: Instant,
    entry: JsValue,
    abort: Option<web_sys::AbortController>,
}

impl Started {
    fn is_done(&self) -> bool {
        field(&self.entry, "done").is_object()
    }
}

fn is_message_url(url: &str) -> bool {
    let path = url.split('?').next().unwrap_or(url);
    path.contains("/api/session/") && path.contains("/message")
}

/// Drops expired prefetch entries (past `STARTED_KEEP`), aborting any still-in-flight request so
/// hung sockets never leak. Within `STARTED_KEEP`, neither settled `done` entries nor still-in-flight
/// entries are evicted during boot.
fn prune_expired(started: &mut Vec<Started>) {
    started.retain(|s| {
        if s.at.elapsed() < STARTED_KEEP {
            return true;
        }
        if !s.is_done()
            && let Some(abort) = &s.abort
        {
            abort.abort();
        }
        false
    });
}

#[wasm_bindgen::prelude::wasm_bindgen(module = "/src/body.js")]
extern "C" {
    /// `{ promise, done }` for a `fetch`'s promise (see [`Started`]).
    #[wasm_bindgen(js_name = readAhead)]
    fn read_ahead(promise: &js_sys::Promise, url: &str) -> JsValue;
}

thread_local! {
    static STARTED: RefCell<Vec<Started>> = const { RefCell::new(Vec::new()) };
    static SWEEP_ARMED: Cell<bool> = const { Cell::new(false) };
}

/// How long a started GET waits to be taken up before it's dropped, so slow cold boots never
/// trigger prefetch eviction cascades while stale unconsumed reads still expire cleanly.
const STARTED_KEEP: Duration = Duration::from_secs(60);

/// Arms a single `setTimeout` sweep so abandoned `STARTED` entries expire and abort cleanly at
/// `STARTED_KEEP` (`60 s`) even when no further GET calls arrive.
fn arm_sweep_after(window: &web_sys::Window, delay: Duration) {
    if SWEEP_ARMED.replace(true) {
        return;
    }
    let ms = delay.as_millis().min(i32::MAX as u128) as i32;
    let callback = Closure::once(move || {
        SWEEP_ARMED.set(false);
        let remaining = STARTED.with_borrow_mut(|started| {
            prune_expired(started);
            started.iter().map(|s| STARTED_KEEP.saturating_sub(s.at.elapsed())).min()
        });
        if let (Some(wait), Some(window)) = (remaining, web_sys::window()) {
            arm_sweep_after(&window, wait.max(Duration::from_millis(50)));
        }
    });
    if window
        .set_timeout_with_callback_and_timeout_and_arguments_0(callback.as_ref().unchecked_ref(), ms)
        .is_ok()
    {
        let _ = callback.into_js_value();
    } else {
        SWEEP_ARMED.set(false);
    }
}

/// Starts a GET of `url` now with the headers its request will send: the browser makes it while
/// the page does other work, and the next GET of `url` from task work takes its answer instead of
/// asking again (several started at once are answered at once). Not again while one for `url`
/// waits to be taken up. The first call also takes over what the page asked before the module
/// loaded (`window.opencodeStarted`, a `Map` of URL to `{ auth, controller, promise, done }`).
pub fn start_get(url: &str, headers: &[(&str, &str)]) {
    let Some(window) = web_sys::window() else { return };
    let auth = authorization(headers).to_owned();
    let has_entries = STARTED.with_borrow_mut(|started| {
        started.extend(page_started(&window));
        prune_expired(started);
        if !started.iter().any(|s| s.url == url && s.auth == auth) {
            let abort = web_sys::AbortController::new().ok();
            let signal = abort.as_ref().map(web_sys::AbortController::signal);
            if let Ok(request) = build("GET", url, headers, None, signal.as_ref(), true) {
                started.push(Started {
                    url: url.to_owned(),
                    auth,
                    at: Instant::now(),
                    entry: read_ahead(&window.fetch_with_request(&request), url),
                    abort,
                });
            }
        }
        !started.is_empty()
    });
    if has_entries {
        arm_sweep_after(&window, STARTED_KEEP);
    }
}

/// What the page started before the module loaded, taken out of the page with a fresh retention
/// clock (`at = Instant::now()`) and each entry's per-request `AbortController`.
fn page_started(window: &web_sys::Window) -> Vec<Started> {
    let name = JsValue::from_str("opencodeStarted");
    let Some(map) = js_sys::Reflect::get(window, &name).ok().and_then(|m| m.dyn_into::<js_sys::Map>().ok()) else { return Vec::new() };
    let _ = js_sys::Reflect::delete_property(window, &name);
    let now = Instant::now();
    let mut out = Vec::new();
    map.for_each(&mut |entry, url| {
        let (Some(url), Some(auth)) = (url.as_string(), field(&entry, "auth").as_string()) else { return };
        let abort = field(&entry, "controller").dyn_into::<web_sys::AbortController>().ok();
        out.push(Started { url, auth, at: now, entry, abort });
    });
    out
}

fn field(object: &JsValue, name: &str) -> JsValue {
    js_sys::Reflect::get(object, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

fn authorization<'a>(headers: &[(&str, &'a str)]) -> &'a str {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("authorization")).map_or("", |(_, v)| *v)
}

/// Drops unsettled non-message GETs [`start_get`] began and aborts their controllers so hung
/// sockets close immediately, while keeping already-settled responses and prefetched `/message`
/// reads intact across boot retries.
pub fn forget_started() {
    STARTED.with_borrow_mut(|started| {
        started.retain(|s| {
            if s.is_done() || is_message_url(&s.url) {
                return true;
            }
            if let Some(abort) = &s.abort {
                abort.abort();
            }
            false
        });
    });
}

/// Whether every GET of `urls` with `headers` was started and has its whole answer in: a read of
/// each then takes it at once, even outside task work (`request_with_headers`).
pub fn started_in(urls: &[String], headers: &[(&str, &str)]) -> bool {
    let Some(window) = web_sys::window() else { return false };
    let auth = authorization(headers);
    let (ready, has_entries) = STARTED.with_borrow_mut(|started| {
        started.extend(page_started(&window));
        prune_expired(started);
        let ready = urls.iter().all(|url| started.iter().any(|s| s.url == *url && s.auth == auth && s.at.elapsed() < STARTED_KEEP && s.is_done()));
        (ready, !started.is_empty())
    });
    if has_entries {
        arm_sweep_after(&window, STARTED_KEEP);
    }
    ready
}

/// The started GET of `url`, taken up: only one whose answer is in, unless the caller can wait.
fn take_started(url: &str, headers: &[(&str, &str)], can_wait: bool) -> Option<Started> {
    let auth = authorization(headers);
    let window = web_sys::window();
    let (taken, has_entries) = STARTED.with_borrow_mut(|started| {
        if let Some(window) = &window {
            started.extend(page_started(window));
        }
        prune_expired(started);
        let taken = started
            .iter()
            .position(|s| s.url == url && s.auth == auth && (can_wait || s.is_done()))
            .map(|i| started.swap_remove(i));
        (taken, !started.is_empty())
    });
    if has_entries
        && let Some(window) = &window
    {
        arm_sweep_after(window, STARTED_KEEP);
    }
    taken
}

/// Only content-addressed `GET /api/experimental/media/<64-lowercase-hex>` responses
/// (`packages/protocol/src/groups/media.ts:5-11`) are immutable and safe for browser HTTP caching;
/// every other endpoint sets `RequestCache::NoStore` to prevent RFC 9111 heuristic caching.
fn is_immutable_media_get(method: &str, url: &str) -> bool {
    if !method.eq_ignore_ascii_case("GET") {
        return false;
    }
    let without_qf = url.split(['?', '#']).next().unwrap_or(url);
    let path = match without_qf.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") => {
            rest.find('/').map_or("", |i| &rest[i..])
        }
        None if without_qf.starts_with('/') => without_qf,
        _ => return false,
    };
    let Some(hash) = path.strip_prefix("/api/experimental/media/") else {
        return false;
    };
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A started GET's answer (`{ status, headers, body, type, redirected }`, [`Started`]).
fn answer(done: &JsValue, manual_redirect: bool) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let opaque_redirect = field(done, "type").as_string().as_deref() == Some("opaqueredirect");
    if opaque_redirect || (manual_redirect && field(done, "redirected").as_bool().unwrap_or(false)) {
        return (302, Vec::new(), Vec::new());
    }
    let status = field(done, "status").as_f64().unwrap_or(0.0) as u16;
    let headers = js_sys::Array::from(&field(done, "headers")).iter().filter_map(|pair| {
        let pair = js_sys::Array::from(&pair);
        Some((pair.get(0).as_string()?.to_ascii_lowercase(), pair.get(1).as_string()?))
    }).collect();
    (status, headers, js_sys::Uint8Array::new(&field(done, "body")).to_vec())
}
fn build(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, signal: Option<&web_sys::AbortSignal>, manual_redirect: bool) -> Result<web_sys::Request, JsValue> {
    let init = web_sys::RequestInit::new();
    init.set_method(method);
    if manual_redirect {
        init.set_redirect(web_sys::RequestRedirect::Manual);
    }
    if !is_immutable_media_get(method, url) {
        init.set_cache(web_sys::RequestCache::NoStore);
    }
    if let Some(signal) = signal {
        init.set_signal(Some(signal));
    }
    let h = web_sys::Headers::new()?;
    for (name, value) in headers {
        h.append(name, value)?;
    }
    init.set_headers(&h);
    if let Some(bytes) = body {
        init.set_body(&js_sys::Uint8Array::from(bytes));
    }
    web_sys::Request::new_with_str_and_init(url, &init)
}

/// Clears a timeout timer on settlement or drop, before freeing any JS callback closure it holds.
struct TimeoutGuard {
    window: web_sys::Window,
    handle: Option<i32>,
    _callback: Option<Closure<dyn FnMut()>>,
}

impl Drop for TimeoutGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.handle {
            self.window.clear_timeout_with_handle(handle);
        }
    }
}

fn arm_timeout(window: &web_sys::Window, abort: &web_sys::AbortController, limit: Duration) -> Option<TimeoutGuard> {
    let abort = abort.clone();
    let callback = Closure::<dyn FnMut()>::new(move || {
        abort.abort();
    });
    let ms = limit.as_millis().min(i32::MAX as u128) as i32;
    let handle = window
        .set_timeout_with_callback_and_timeout_and_arguments_0(callback.as_ref().unchecked_ref(), ms)
        .ok()?;
    Some(TimeoutGuard { window: window.clone(), handle: Some(handle), _callback: Some(callback) })
}

/// Races a pre-started GET promise against `timeout`, clearing the timer on settlement and
/// aborting that entry's `AbortController` on timeout so hung sockets never leak.
fn wait_started(
    promise: &js_sys::Promise,
    abort: Option<&web_sys::AbortController>,
    window: &web_sys::Window,
    timeout: Option<Duration>,
    aborted: Option<&Cell<bool>>,
) -> Option<Result<JsValue, Error>> {
    let fail = || if aborted.is_some_and(Cell::get) { Error::Io("request aborted".to_owned()) } else { Error::Io(CONN_FAILED.to_owned()) };
    let Some(limit) = timeout else {
        return Some(rune_core::task::wait(promise)?.map_err(|_| fail()));
    };
    if limit.is_zero() {
        if let Some(abort) = abort { abort.abort(); }
        return Some(Err(Error::Timeout(Timeout)));
    }
    const SENTINEL: &str = "__ureq_web_timeout__";
    let mut handle = None;
    let ms = limit.as_millis().min(i32::MAX as u128) as i32;
    let timer = js_sys::Promise::new(&mut |resolve, _| {
        handle = window.set_timeout_with_callback_and_timeout_and_arguments_1(&resolve, ms, &JsValue::from_str(SENTINEL)).ok();
    });
    let _clear = TimeoutGuard { window: window.clone(), handle, _callback: None };
    let raced = js_sys::Promise::race(&js_sys::Array::of2(promise, &timer));
    match rune_core::task::wait(&raced)? {
        Ok(v) if v.as_string().as_deref() == Some(SENTINEL) => {
            if let Some(abort) = abort { abort.abort(); }
            Some(Err(Error::Timeout(Timeout)))
        }
        Ok(v) => Some(Ok(v)),
        Err(_) => Some(Err(fail())),
    }
}

/// A `fetch` task work waits on, or a started GET's answer already in; `None` outside task work.
fn fetch(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, opts: FetchOpts) -> Option<Result<(u16, Vec<(String, String)>, Vec<u8>), Error>> {
    let can_wait = rune_core::task::can_wait();
    if let Some(started) = (method == "GET" && body.is_none()).then(|| take_started(url, headers, can_wait)).flatten() {
        // In already: no wait at all.
        let done = field(&started.entry, "done");
        if done.is_object() { return Some(Ok(answer(&done, opts.manual_redirect))); }
        let promise: js_sys::Promise = field(&started.entry, "promise").unchecked_into();
        let (in_flight, aborted_flag) = abort::register_in_flight_abort(started.abort.as_ref());
        let waited = match web_sys::window() {
            Some(window) => wait_started(&promise, started.abort.as_ref(), &window, opts.timeout, aborted_flag.as_deref())?,
            None => rune_core::task::wait(&promise)?.map_err(|_| {
                if aborted_flag.as_deref().is_some_and(Cell::get) { Error::Io("request aborted".to_owned()) } else { Error::Io(CONN_FAILED.to_owned()) }
            }),
        };
        drop(in_flight);
        return Some(waited.map(|done| answer(&done, opts.manual_redirect)));
    }
    // Outside task work nothing can wait: the fetch, and the XMLHttpRequest after it, would go out.
    if !can_wait { return None; }
    if opts.timeout.is_some_and(|d| d.is_zero()) { return Some(Err(Error::Timeout(Timeout))); }
    let window = web_sys::window()?;
    let Ok(abort) = web_sys::AbortController::new() else { return Some(Err(Error::Io(CONN_FAILED.to_owned()))); };
    let promise = match build(method, url, headers, body, Some(&abort.signal()), opts.manual_redirect) {
        Ok(request) => window.fetch_with_request(&request),
        Err(_) => return Some(Err(Error::Io(CONN_FAILED.to_owned()))),
    };
    let (in_flight, aborted_flag) = abort::register_in_flight_abort(Some(&abort));
    let guard = opts.timeout.and_then(|limit| arm_timeout(&window, &abort, limit));
    let entry = read_ahead(&promise, url);
    let result: js_sys::Promise = field(&entry, "promise").unchecked_into();
    let waited = rune_core::task::wait(&result)?;
    let was_aborted = aborted_flag.as_deref().is_some_and(Cell::get);
    drop(in_flight);
    drop(guard);
    match waited {
        Ok(done) => Some(Ok(answer(&done, opts.manual_redirect))),
        Err(_) if was_aborted => Some(Err(Error::Io("request aborted".to_owned()))),
        Err(_) if abort.signal().aborted() => Some(Err(Error::Timeout(Timeout))),
        Err(_) => Some(Err(Error::Io(CONN_FAILED.to_owned()))),
    }
}

fn send(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Result<web_sys::XmlHttpRequest, JsValue> {
    let xhr = web_sys::XmlHttpRequest::new()?;
    xhr.open_with_async(method, url, false)?;
    // A synchronous page request can't ask for bytes; this charset hands each byte back as a char.
    xhr.override_mime_type("text/plain; charset=x-user-defined")?;
    for (name, value) in headers {
        xhr.set_request_header(name, value)?;
    }
    match body {
        Some(bytes) => xhr.send_with_opt_u8_array(Some(bytes))?,
        None => xhr.send()?,
    }
    Ok(xhr)
}

fn body_bytes(xhr: &web_sys::XmlHttpRequest) -> Vec<u8> {
    let text = xhr.response_text().ok().flatten().unwrap_or_default();
    text.chars().map(|c| (c as u32 & 0xff) as u8).collect()
}
