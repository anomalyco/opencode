//! The part of ureq's API the app and its crates use, over a page's `fetch` with
//! `RequestCredentials::SameOrigin` by default (opt out via `Config::omit_credentials`), so the
//! same request code runs natively and in a browser (a file names it `ureq` on the web:
//! `#[cfg(target_arch = "wasm32")] use ureq_web as ureq;`). Requests run asynchronously via
//! `wasm_bindgen_futures::JsFuture`, honoring global timeouts via `AbortController`, and resolve
//! on poll #1 when adopting an already-settled prefetch so `try_block_on_ready` succeeds on frame 0.
//! Synchronous `XMLHttpRequest` is intentionally absent so `omit_credentials` callers never attach cookies.

#![cfg(target_arch = "wasm32")]
#![forbid(unsafe_code)]

mod abort;
mod limits;
mod started;

use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::fmt;
use std::future::Future;
use std::io::{Cursor, Read};
use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

pub use abort::{abort_tag, abort_tag_prefix, with_abort_tag_async};
pub use http;
use limits::{CacheMode, RawAnswer, cache_mode, effective_limit, js_limit_arg, parse_answer};
pub use started::{drop_started, forget_started, start_get, started_in};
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
    omit_credentials: bool,
}

pub struct Config {
    status_errors: bool,
    timeout: Option<Duration>,
    max_redirects: Option<u32>,
    omit_credentials: bool,
}

/// ureq's per-method `Agent` shorthands (`agent.get(url)`, ...).
macro_rules! methods {
    ($($name:ident($method:literal) -> $body:ident),* $(,)?) => {
        $(pub fn $name(&self, url: impl AsRef<str>) -> RequestBuilder<$body> {
            RequestBuilder { parts: self.request_parts($method, url.as_ref()), body: PhantomData }
        })*
    };
}

impl Agent {
    pub fn config_builder() -> Config {
        Config { status_errors: true, timeout: None, max_redirects: None, omit_credentials: false }
    }
    methods! {
        get("GET") -> WithoutBody, head("HEAD") -> WithoutBody, delete("DELETE") -> WithoutBody,
        post("POST") -> WithBody, put("PUT") -> WithBody, patch("PATCH") -> WithBody,
    }
    /// Sends a request built with `http`'s builder asynchronously over `fetch`.
    pub fn run_async<B: AsSendBody>(&self, request: http::Request<B>) -> SendFuture {
        let (parts, body) = request.into_parts();
        self.run_parts(parts, body.into_bytes())
    }
    #[inline(never)]
    fn run_parts(&self, parts: http::request::Parts, body: std::io::Result<Vec<u8>>) -> SendFuture {
        let req = body.map_err(|e| Error::Io(e.to_string())).map(|bytes| {
            let headers = parts.headers.iter().filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned()))).collect();
            let req = RequestParts { method: Cow::Owned(parts.method.as_str().to_owned()), url: parts.uri.to_string(), headers, status_errors: self.status_errors, opts: self.fetch_opts() };
            (req, (!bytes.is_empty()).then_some(bytes))
        });
        execute_request(req)
    }
    fn fetch_opts(&self) -> FetchOpts {
        FetchOpts { timeout: self.timeout, manual_redirect: self.max_redirects == Some(0), max_body_bytes: None, omit_credentials: self.omit_credentials }
    }
    #[inline(never)]
    fn request_parts(&self, method: &'static str, url: &str) -> RequestParts {
        RequestParts { method: Cow::Borrowed(method), url: url.to_owned(), headers: Vec::new(), status_errors: self.status_errors, opts: self.fetch_opts() }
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
    /// Sends `credentials: 'omit'` instead of `'same-origin'` and skips adopting prefetches.
    pub fn omit_credentials(mut self) -> Self {
        self.omit_credentials = true;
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

/// A request's own settings (`RequestBuilder::config`), overriding the agent's global timeout,
/// redirect policy, and explicit per-request JS body byte cap.
pub struct RequestConfig<B>(RequestBuilder<B>);

impl<B> RequestConfig<B> {
    pub fn timeout_global(mut self, timeout: Option<Duration>) -> Self {
        self.0.parts.opts.timeout = timeout;
        self
    }
    pub fn max_redirects(mut self, max: u32) -> Self {
        self.0.parts.opts.manual_redirect = max == 0;
        self
    }
    /// Sets the explicit response body byte cap enforced in `body.js` before Wasm allocation.
    pub fn max_body_bytes(mut self, limit: u64) -> Self {
        self.0.parts.opts.max_body_bytes = Some(limit);
        self
    }
    pub fn build(self) -> RequestBuilder<B> {
        self.0
    }
}

impl From<Config> for Agent {
    fn from(config: Config) -> Agent {
        Agent { status_errors: config.status_errors, timeout: config.timeout, max_redirects: config.max_redirects, omit_credentials: config.omit_credentials }
    }
}

/// `ureq::get`: a GET on a default agent.
pub fn get(url: impl AsRef<str>) -> RequestBuilder<WithoutBody> {
    Agent::from(Agent::config_builder()).get(url.as_ref())
}

#[derive(Clone, Copy, Default)]
struct FetchOpts {
    timeout: Option<Duration>,
    manual_redirect: bool,
    max_body_bytes: Option<u64>,
    omit_credentials: bool,
}

struct RequestParts {
    method: Cow<'static, str>,
    url: String,
    headers: Vec<(String, String)>,
    status_errors: bool,
    opts: FetchOpts,
}

impl RequestParts {
    #[inline(never)]
    fn push_header(&mut self, name: &str, value: &str) {
        self.headers.push((name.to_owned(), value.to_owned()));
    }
    #[inline(never)]
    fn send_async(self, body: std::io::Result<Vec<u8>>) -> SendFuture {
        execute_request(body.map(|bytes| (self, Some(bytes))).map_err(|e| Error::Io(e.to_string())))
    }
}

/// Boxed request future with an outlined `poll` boundary so callers do not inline the fetch,
/// prefetch, timeout, and header-decoding state machine at every `.await` arm.
#[must_use = "futures do nothing unless you `.await` or poll them"]
pub struct SendFuture(Pin<Box<dyn Future<Output = Result<Response, Error>>>>);

impl Future for SendFuture {
    type Output = Result<Response, Error>;
    #[inline(never)]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.0.as_mut().poll(cx)
    }
}

#[inline(never)]
fn execute_request(req: Result<(RequestParts, Option<Vec<u8>>), Error>) -> SendFuture {
    SendFuture(Box::pin(execute_owned(req)))
}

async fn execute_owned(req: Result<(RequestParts, Option<Vec<u8>>), Error>) -> Result<Response, Error> {
    let (req, body) = req?;
    let headers: Vec<(&str, &str)> = req.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let raw = fetch_async(&req.method, &req.url, &headers, body.as_deref(), req.opts).await?;
    if req.status_errors && raw.status >= 400 {
        return Err(Error::StatusCode(raw.status));
    }
    let mut map = http::HeaderMap::new();
    for (k, v) in raw.headers {
        if let (Ok(k), Ok(v)) = (http::HeaderName::from_bytes(k.as_bytes()), http::HeaderValue::from_str(&v)) {
            map.append(k, v);
        }
    }
    Ok(Response {
        status: http::StatusCode::from_u16(raw.status).unwrap_or(http::StatusCode::OK),
        headers: map,
        body: Body { bytes: raw.bytes, exceeded: raw.exceeded },
    })
}

pub struct WithBody;
pub struct WithoutBody;

pub struct RequestBuilder<B> {
    parts: RequestParts,
    body: PhantomData<B>,
}

impl<B> RequestBuilder<B> {
    pub fn header(mut self, name: impl AsRef<str>, value: impl AsRef<str>) -> Self {
        self.parts.push_header(name.as_ref(), value.as_ref());
        self
    }
    pub fn config(self) -> RequestConfig<B> {
        RequestConfig(self)
    }
}

impl RequestBuilder<WithoutBody> {
    #[inline(never)]
    pub fn call_async(self) -> SendFuture {
        execute_request(Ok((self.parts, None)))
    }
    pub fn force_send_body(self) -> RequestBuilder<WithBody> {
        RequestBuilder { parts: self.parts, body: PhantomData }
    }
}

impl RequestBuilder<WithBody> {
    pub fn send_async(self, body: impl AsSendBody) -> SendFuture {
        self.parts.send_async(body.into_bytes())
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

pub struct Body {
    bytes: Vec<u8>,
    exceeded: Option<u64>,
}

impl Body {
    pub fn read_to_string(&mut self) -> Result<String, Error> {
        if let Some(limit) = self.exceeded {
            return Err(Error::BodyExceedsLimit(limit));
        }
        String::from_utf8(std::mem::take(&mut self.bytes)).map_err(|e| Error::Io(e.to_string()))
    }
    pub fn read_to_vec(&mut self) -> Result<Vec<u8>, Error> {
        if let Some(limit) = self.exceeded {
            return Err(Error::BodyExceedsLimit(limit));
        }
        Ok(std::mem::take(&mut self.bytes))
    }
    /// Moves the buffered bytes and any JS-side overflow limit out with zero copies.
    pub fn into_parts(self) -> (Vec<u8>, Option<u64>) {
        (self.bytes, self.exceeded)
    }
    pub fn with_config(&mut self) -> BodyConfig<'_> {
        BodyConfig { body: self, limit: u64::MAX }
    }
    pub fn into_reader(self) -> impl Read {
        BodyReader { cursor: Cursor::new(self.bytes), exceeded: self.exceeded }
    }
    pub fn as_reader(&mut self) -> impl Read + '_ {
        BodyReader { cursor: Cursor::new(std::mem::take(&mut self.bytes)), exceeded: self.exceeded }
    }
}

/// Streaming [`Read`] adapter for [`Body`] that surfaces JS-side overflow as an explicit
/// `io::Error` wrapping [`Error::BodyExceedsLimit`] instead of silently yielding truncated bytes.
struct BodyReader {
    cursor: Cursor<Vec<u8>>,
    exceeded: Option<u64>,
}

impl Read for BodyReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(limit) = self.exceeded {
            return Err(std::io::Error::other(Error::BodyExceedsLimit(limit)));
        }
        self.cursor.read(buf)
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
        if let Some(limit) = self.body.exceeded {
            return Err(Error::BodyExceedsLimit(limit.min(self.limit)));
        }
        let within = self.body.bytes.len() as u64 <= self.limit;
        within.then_some(()).ok_or(Error::BodyExceedsLimit(self.limit))
    }
}

const CONN_FAILED: &str = "connection failed: the browser couldn't reach the server";

const FLAG_MANUAL_REDIRECT: u8 = 1 << 0;
const FLAG_OMIT_CREDENTIALS: u8 = 1 << 1;
const FLAG_CACHE_NO_STORE: u8 = 1 << 2;
const FLAG_CACHE_NO_CACHE: u8 = 2 << 2;

#[wasm_bindgen::prelude::wasm_bindgen(module = "/src/body.js")]
extern "C" {
    /// Returns the shared `boundedBody` handle so `fetch.js` stays free of relative imports.
    #[wasm_bindgen(js_name = boundedBodyRef)]
    fn bounded_body_ref_js() -> js_sys::Function;
}

#[wasm_bindgen::prelude::wasm_bindgen(module = "/src/fetch.js")]
extern "C" {
    /// Builds `Request`, invokes `fetch`, and resolves to `reader(...)` in one bridge call.
    #[allow(clippy::too_many_arguments)]
    #[wasm_bindgen(js_name = fetchBounded, catch)]
    fn fetch_bounded_js(
        reader: &js_sys::Function,
        method: &str,
        url: &str,
        headers: Option<&str>,
        body: Option<&[u8]>,
        signal: Option<&web_sys::AbortSignal>,
        flags: u8,
        max_bytes: Option<f64>,
    ) -> Result<js_sys::Promise, JsValue>;

    /// Builds a GET `Request`, invokes `fetch`, and returns a `{ promise, done }` prefetch entry.
    #[wasm_bindgen(js_name = startFetch, catch)]
    fn start_fetch_js(
        reader: &js_sys::Function,
        url: &str,
        headers: Option<&str>,
        signal: Option<&web_sys::AbortSignal>,
        flags: u8,
        max_bytes: Option<f64>,
    ) -> Result<started::StartedEntry, JsValue>;
}

thread_local! {
    static BOUNDED_BODY: OnceCell<js_sys::Function> = const { OnceCell::new() };
}

fn request_flags(method: &str, url: &str, manual_redirect: bool, omit_credentials: bool) -> u8 {
    let mut flags = 0u8;
    if manual_redirect {
        flags |= FLAG_MANUAL_REDIRECT;
    }
    if omit_credentials {
        flags |= FLAG_OMIT_CREDENTIALS;
    }
    flags |= match cache_mode(method, url) {
        CacheMode::Default => 0,
        CacheMode::NoStore => FLAG_CACHE_NO_STORE,
        CacheMode::NoCache => FLAG_CACHE_NO_CACHE,
    };
    flags
}

/// Encodes `(name, value)` pairs as UTF-16 code-unit length-prefixed `<len>:<text>` records so
/// `fetch.js` rebuilds `Headers` via `append` (preserving duplicates and invalid-header errors)
/// without per-header Wasm-to-JS calls.
fn encode_headers(headers: &[(&str, &str)]) -> Option<String> {
    if headers.is_empty() {
        return None;
    }
    let cap = headers.iter().map(|(k, v)| k.len() + v.len() + 10).sum();
    let mut out = String::with_capacity(cap);
    for (name, value) in headers {
        push_js_len_prefixed(&mut out, name);
        push_js_len_prefixed(&mut out, value);
    }
    Some(out)
}

fn push_js_len_prefixed(out: &mut String, s: &str) {
    let mut n = if s.is_ascii() { s.len() } else { s.encode_utf16().count() };
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if let Ok(digits) = std::str::from_utf8(&buf[i..]) {
        out.push_str(digits);
    }
    out.push(':');
    out.push_str(s);
}

pub(crate) fn start_fetch_entry(
    url: &str,
    headers: &[(&str, &str)],
    signal: Option<&web_sys::AbortSignal>,
    max_bytes: Option<f64>,
) -> Result<started::StartedEntry, JsValue> {
    let encoded = encode_headers(headers);
    let flags = request_flags("GET", url, true, false);
    BOUNDED_BODY.with(|cell| start_fetch_js(cell.get_or_init(bounded_body_ref_js), url, encoded.as_deref(), signal, flags, max_bytes))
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

/// Races a pre-started GET promise against `timeout`, clearing the timer on settlement or drop
/// and aborting that entry's `AbortController` on timeout so hung sockets never leak.
async fn wait_started_async(
    promise: &js_sys::Promise,
    abort: Option<&web_sys::AbortController>,
    window: &web_sys::Window,
    timeout: Option<Duration>,
    aborted: Option<&Cell<bool>>,
) -> Result<JsValue, Error> {
    let fail = || if aborted.is_some_and(Cell::get) { Error::Io("request aborted".to_owned()) } else { Error::Io(CONN_FAILED.to_owned()) };
    let Some(limit) = timeout else {
        return wasm_bindgen_futures::JsFuture::from(promise.clone()).await.map_err(|_| fail());
    };
    if limit.is_zero() {
        if let Some(abort) = abort { abort.abort(); }
        return Err(Error::Timeout(Timeout));
    }
    const SENTINEL: &str = "__ureq_web_timeout__";
    let mut handle = None;
    let ms = limit.as_millis().min(i32::MAX as u128) as i32;
    let timer = js_sys::Promise::new(&mut |resolve, _| {
        handle = window.set_timeout_with_callback_and_timeout_and_arguments_1(&resolve, ms, &JsValue::from_str(SENTINEL)).ok();
    });
    let _clear = TimeoutGuard { window: window.clone(), handle, _callback: None };
    let raced = js_sys::Promise::race(&js_sys::Array::of2(promise, &timer));
    match wasm_bindgen_futures::JsFuture::from(raced).await {
        Ok(v) if v.as_string().as_deref() == Some(SENTINEL) => {
            if let Some(abort) = abort { abort.abort(); }
            Err(Error::Timeout(Timeout))
        }
        Ok(v) => Ok(v),
        Err(_) => Err(fail()),
    }
}

/// Runs `fetch` asynchronously, resolving on poll #1 before any `.await` when an already-settled
/// prefetch is adopted (skipped when `opts.omit_credentials` is set).
async fn fetch_async(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>, opts: FetchOpts) -> Result<RawAnswer, Error> {
    if abort::is_current_aborted() { return Err(Error::Io("request aborted".to_owned())); }
    let requested_limit = effective_limit(url, opts.max_body_bytes);
    if let Some(started) = (method == "GET" && body.is_none() && !opts.omit_credentials).then(|| started::take_started(url, headers, requested_limit)).flatten() {
        // In already: return before any `.await` so `try_block_on_ready` resolves on poll #1.
        let done = started.entry.done();
        if done.is_object() { return Ok(parse_answer(&done, opts.manual_redirect, method, requested_limit)); }
        let promise = started.entry.promise();
        let (mut in_flight, aborted_flag) = abort::register_in_flight_abort(started.abort.as_ref());
        let waited = match web_sys::window() {
            Some(window) => wait_started_async(&promise, started.abort.as_ref(), &window, opts.timeout, aborted_flag.as_deref()).await,
            None => wasm_bindgen_futures::JsFuture::from(promise).await.map_err(|_| {
                if aborted_flag.as_deref().is_some_and(Cell::get) { Error::Io("request aborted".to_owned()) } else { Error::Io(CONN_FAILED.to_owned()) }
            }),
        };
        in_flight.finish();
        return waited.map(|done| parse_answer(&done, opts.manual_redirect, method, requested_limit));
    }
    if opts.timeout.is_some_and(|d| d.is_zero()) { return Err(Error::Timeout(Timeout)); }
    let Some(window) = web_sys::window() else { return Err(Error::Io(CONN_FAILED.to_owned())); };
    let Ok(abort) = web_sys::AbortController::new() else { return Err(Error::Io(CONN_FAILED.to_owned())); };
    let result = {
        let encoded = encode_headers(headers);
        let flags = request_flags(method, url, opts.manual_redirect, opts.omit_credentials);
        BOUNDED_BODY.with(|cell| {
            fetch_bounded_js(cell.get_or_init(bounded_body_ref_js), method, url, encoded.as_deref(), body, Some(&abort.signal()), flags, js_limit_arg(requested_limit))
        })
    };
    let Ok(result) = result else {
        return Err(Error::Io(CONN_FAILED.to_owned()));
    };
    let (mut in_flight, aborted_flag) = abort::register_in_flight_abort(Some(&abort));
    let guard = opts.timeout.and_then(|limit| arm_timeout(&window, &abort, limit));
    let waited = wasm_bindgen_futures::JsFuture::from(result).await;
    let was_aborted = aborted_flag.as_deref().is_some_and(Cell::get);
    in_flight.finish();
    drop(guard);
    match waited {
        Ok(done) => Ok(parse_answer(&done, opts.manual_redirect, method, requested_limit)),
        Err(_) if was_aborted => Err(Error::Io("request aborted".to_owned())),
        Err(_) if abort.signal().aborted() => Err(Error::Timeout(Timeout)),
        Err(_) => Err(Error::Io(CONN_FAILED.to_owned())),
    }
}
