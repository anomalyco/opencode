//! OpenTelemetry traces for a local collector (Motel): OTLP/HTTP JSON to a loopback address,
//! posted by one background thread. The caller's thread only pushes finished spans onto a
//! channel; when nothing listens the batch is dropped. Callers put ids, counts, sizes and
//! timings on spans, never user text.
//!
//! An app calls [`start`] (or [`start_when_listening`] to stay off until a loopback listener is
//! confirmed up) once with its service name and where to send (none: off), then makes spans.
//! [`capture`] collects one thread's spans instead of sending them, for tests.
use std::cell::RefCell;
use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::sync::{Mutex, OnceLock, atomic::{AtomicU64, Ordering}, mpsc::{Sender, channel}};
use std::time::Duration;

pub use web_time::Instant;
use web_time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// Motel's OTLP/HTTP receiver.
pub const MOTEL: &str = "127.0.0.1:27686";
const PATH: &str = "/v1/traces";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ctx { trace: u128, span: u64 }

pub struct Span {
    ctx: Ctx,
    parent: Option<u64>,
    name: &'static str,
    pub start: Instant,
    attrs: Vec<(&'static str, Value)>,
}

impl Span {
    pub fn root(name: &'static str) -> Self {
        Self { ctx: Ctx { trace: (u128::from(id()) << 64) | u128::from(id()), span: id() }, parent: None, name, start: Instant::now(), attrs: vec![] }
    }

    pub fn child(parent: Ctx, name: &'static str) -> Self {
        Self { ctx: Ctx { trace: parent.trace, span: id() }, parent: Some(parent.span), name, start: Instant::now(), attrs: vec![] }
    }

    pub fn ctx(&self) -> Ctx { self.ctx }

    pub fn at(mut self, start: Instant) -> Self {
        self.start = start;
        self
    }

    pub fn attr(mut self, key: &'static str, value: impl Into<Value>) -> Self {
        if !on() { return self; }
        self.attrs.push((key, value.into()));
        self
    }

    pub fn end_at(self, end: Instant) {
        if !on() { return; }
        let attrs: Vec<Value> = self.attrs.into_iter().map(|(k, v)| json!({"key": k, "value": any(v)})).collect();
        let mut span = json!({
            "traceId": format!("{:032x}", self.ctx.trace), "spanId": format!("{:016x}", self.ctx.span),
            "name": self.name, "kind": 1,
            "startTimeUnixNano": unix_nanos(self.start).to_string(), "endTimeUnixNano": unix_nanos(end.max(self.start)).to_string(),
            "attributes": attrs,
        });
        if let Some(p) = self.parent { span["parentSpanId"] = format!("{p:016x}").into(); }
        if CAPTURE.with(|c| c.borrow_mut().as_mut().map(|c| c.push(span.clone())).is_some()) { return; }
        if let Some((out, epoch)) = active_exporter() { out.send((epoch, span)).ok(); }
    }
}

/// A finished interval as a child of `parent`.
pub fn record(parent: Ctx, name: &'static str, (start, end): (Instant, Instant), attrs: Vec<(&'static str, Value)>) {
    if !on() { return; }
    let mut s = Span::child(parent, name).at(start);
    s.attrs = attrs;
    s.end_at(end);
}

pub fn ms(d: Duration) -> f64 { (d.as_secs_f64() * 1e6).round() / 1e3 }

fn any(v: Value) -> Value {
    match v {
        Value::Bool(b) => json!({"boolValue": b}),
        Value::Number(n) if n.is_i64() || n.is_u64() => json!({"intValue": n.to_string()}),
        Value::Number(n) => json!({"doubleValue": n.as_f64()}),
        Value::String(s) => json!({"stringValue": s}),
        other => json!({"stringValue": other.to_string()}),
    }
}

fn id() -> u64 {
    static N: AtomicU64 = AtomicU64::new(0);
    static SEED: OnceLock<std::collections::hash_map::RandomState> = OnceLock::new();
    let mut h = SEED.get_or_init(Default::default).build_hasher();
    h.write_u64(N.fetch_add(1, Ordering::Relaxed));
    h.finish().max(1)
}

fn unix_nanos(t: Instant) -> u128 {
    static ANCHOR: OnceLock<(Instant, u128)> = OnceLock::new();
    // Anchors monotonic span timestamps to Unix epoch once; web_time uses std::time on native and browser clocks on wasm32.
    #[allow(clippy::disallowed_methods)]
    let (at, unix) = *ANCHOR.get_or_init(|| (Instant::now(), SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())));
    if t >= at { unix + (t - at).as_nanos() } else { unix.saturating_sub((at - t).as_nanos()) }
}

thread_local! {
    /// Spans this thread ends, instead of sending them (`capture`).
    static CAPTURE: RefCell<Option<Vec<Value>>> = const { RefCell::new(None) };
}

/// Runs `f` with this thread's spans collected instead of sent, and returns them.
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, Vec<Value>) {
    CAPTURE.with(|c| *c.borrow_mut() = Some(vec![]));
    let r = f();
    (r, CAPTURE.with(|c| c.borrow_mut().take().unwrap_or_default()))
}

/// Whether spans go anywhere: a `capture` is running, or an active exporter has a target.
///
/// When configured via [`start_when_listening`], this returns `false` until a background loopback
/// probe confirms the listener is accepting connections, avoiding span allocation and exporter
/// thread startup when nothing listens.
pub fn on() -> bool {
    if CAPTURE.with(|c| c.borrow().is_some()) {
        return true;
    }
    let Some(cfg) = CONFIG.get() else { return false };
    match cfg.target {
        Target::Off => false,
        Target::Always(_) => exporter().is_some(),
        Target::WhenListening(to) => listener_ready(to) && exporter().is_some(),
    }
}

/// Where a setting sends: `1` is Motel, otherwise `host:port` or `http://host:port[/v1/traces]`
/// on loopback. Anything else (`0`, empty, another host) is off.
pub fn endpoint(setting: &str) -> Option<SocketAddr> {
    let v = setting.trim();
    if v == "1" { return MOTEL.parse().ok(); }
    let rest = v.strip_prefix("http://").unwrap_or(v);
    let host = rest.split('/').next()?;
    // Copies the host only when it names `localhost`.
    let host: std::borrow::Cow<'_, str> = if host.contains("localhost") { host.replace("localhost", "127.0.0.1").into() } else { host.into() };
    host.parse::<SocketAddr>().ok().filter(|a| a.ip().is_loopback())
}

#[derive(Clone, Copy)]
enum Target {
    Off,
    Always(SocketAddr),
    WhenListening(SocketAddr),
}

struct Exporter { service: &'static str, version: &'static str, target: Target }

static CONFIG: OnceLock<Exporter> = OnceLock::new();

/// Names the service and where its spans go (`None`: nowhere). The first call wins.
pub fn start(service: &'static str, version: &'static str, to: Option<SocketAddr>) {
    CONFIG.get_or_init(|| Exporter { service, version, target: to.map_or(Target::Off, Target::Always) });
}

/// Like [`start`], but keeps recording off and skips spawning `otel-export` until an off-thread
/// loopback connect probe confirms `to` is listening, cooling down for 30 s after any failed
/// probe, failed exporter spawn, or failed transport POST (connect/write). The first call wins.
pub fn start_when_listening(service: &'static str, version: &'static str, to: SocketAddr) {
    CONFIG.get_or_init(|| Exporter { service, version, target: Target::WhenListening(to) });
}

const PROBE_TIMEOUT: Duration = Duration::from_millis(150);
const PROBE_COOLDOWN_MS: u64 = 30_000;
const RAW_IDLE: u64 = 0;
const RAW_PROBING: u64 = 1;
const RAW_UP: u64 = 2;
const RAW_COOLDOWN_BASE: u64 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProbeState {
    Idle,
    Probing,
    Up,
    Cooldown { retry_at_ms: u64 },
}

#[derive(Clone, Copy)]
enum ProbeEvent {
    Check { now_ms: u64 },
    ProbeOk,
    ProbeFailed { now_ms: u64 },
    SpawnFailed { now_ms: u64 },
    PostFailed { now_ms: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProbeEffect {
    None,
    SpawnProbe,
}

impl ProbeState {
    fn from_raw(raw: u64) -> Self {
        match raw {
            RAW_IDLE => Self::Idle,
            RAW_PROBING => Self::Probing,
            RAW_UP => Self::Up,
            n => Self::Cooldown { retry_at_ms: n - RAW_COOLDOWN_BASE },
        }
    }

    fn to_raw(self) -> u64 {
        match self {
            Self::Idle => RAW_IDLE,
            Self::Probing => RAW_PROBING,
            Self::Up => RAW_UP,
            Self::Cooldown { retry_at_ms } => RAW_COOLDOWN_BASE.saturating_add(retry_at_ms),
        }
    }

    fn step(self, event: ProbeEvent) -> (Self, ProbeEffect) {
        match (self, event) {
            (Self::Idle, ProbeEvent::Check { .. }) => (Self::Probing, ProbeEffect::SpawnProbe),
            (Self::Cooldown { retry_at_ms }, ProbeEvent::Check { now_ms }) if now_ms >= retry_at_ms => {
                (Self::Probing, ProbeEffect::SpawnProbe)
            }
            (Self::Probing, ProbeEvent::ProbeOk) => (Self::Up, ProbeEffect::None),
            (Self::Probing, ProbeEvent::ProbeFailed { now_ms })
            | (Self::Up, ProbeEvent::SpawnFailed { now_ms } | ProbeEvent::PostFailed { now_ms }) => (
                Self::Cooldown { retry_at_ms: now_ms.saturating_add(PROBE_COOLDOWN_MS) },
                ProbeEffect::None,
            ),
            (state, _) => (state, ProbeEffect::None),
        }
    }
}

type QueuedSpan = (u64, Value);

static PROBE_STATE: AtomicU64 = AtomicU64::new(RAW_IDLE);
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn monotonic_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = *START.get_or_init(Instant::now);
    let now = Instant::now();
    let millis = if now >= start { (now - start).as_millis() } else { 0 };
    u64::try_from(millis).unwrap_or(u64::MAX)
}

fn current_generation_if_up() -> Option<u64> {
    if PROBE_STATE.load(Ordering::Acquire) != RAW_UP {
        return None;
    }
    Some(GENERATION.load(Ordering::Acquire))
}

fn step_probe(event: ProbeEvent) -> ProbeEffect {
    let mut raw = PROBE_STATE.load(Ordering::Acquire);
    loop {
        let current = ProbeState::from_raw(raw);
        let (next, effect) = current.step(event);
        if next == current {
            return effect;
        }
        match PROBE_STATE.compare_exchange_weak(raw, next.to_raw(), Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return effect,
            Err(observed) => raw = observed,
        }
    }
}

struct ProbeGuard(bool);

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        if self.0 {
            step_probe(ProbeEvent::ProbeFailed { now_ms: monotonic_ms() });
        }
    }
}

#[cold]
#[inline(never)]
fn spawn_probe(to: SocketAddr) {
    let spawned = std::thread::Builder::new().name("otel-probe".into()).spawn(move || {
        let mut guard = ProbeGuard(true);
        let event = if std::net::TcpStream::connect_timeout(&to, PROBE_TIMEOUT).is_ok() {
            GENERATION.fetch_add(1, Ordering::Release);
            ProbeEvent::ProbeOk
        } else {
            ProbeEvent::ProbeFailed { now_ms: monotonic_ms() }
        };
        guard.0 = false;
        step_probe(event);
    });
    if spawned.is_err() {
        step_probe(ProbeEvent::ProbeFailed { now_ms: monotonic_ms() });
    }
}

fn listener_ready(to: SocketAddr) -> bool {
    let now_ms = match ProbeState::from_raw(PROBE_STATE.load(Ordering::Acquire)) {
        ProbeState::Up => return true,
        ProbeState::Probing => return false,
        ProbeState::Idle => 0,
        ProbeState::Cooldown { retry_at_ms } => {
            let now_ms = monotonic_ms();
            if now_ms < retry_at_ms {
                return false;
            }
            now_ms
        }
    };
    if step_probe(ProbeEvent::Check { now_ms }) == ProbeEffect::SpawnProbe {
        spawn_probe(to);
    }
    false
}

fn active_exporter() -> Option<(&'static Sender<QueuedSpan>, u64)> {
    match CONFIG.get()?.target {
        Target::Off => None,
        Target::Always(_) => exporter().map(|tx| (tx, 0)),
        Target::WhenListening(_) => {
            let epoch = current_generation_if_up()?;
            exporter().map(|tx| (tx, epoch))
        }
    }
}

/// This machine's name, from the system, trimmed; none if it has none. Never a program started to
/// print it: `hostname`, a console program started from the app, opened a console window (on
/// Windows Terminal's desktop, when it is the default terminal) on every launch that sent a span.
fn host_name() -> Option<String> {
    let mut host = system_host_name()?;
    // Reuses the system's `String` unless trimming changed it.
    let trimmed = host.trim();
    if trimmed.len() != host.len() {
        host = trimmed.to_owned();
    }
    (!host.is_empty()).then_some(host)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn system_host_name() -> Option<String> {
    use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
    let mut len = 0u32;
    // SAFETY: a null buffer asks for the length the name needs, in u16s with its NUL.
    unsafe { GetComputerNameExW(ComputerNameDnsHostname, std::ptr::null_mut(), &mut len) };
    let mut name = vec![0u16; len as usize];
    // SAFETY: `name` holds `len` u16s; on success `len` becomes the name's length without its NUL.
    let ok = unsafe { GetComputerNameExW(ComputerNameDnsHostname, name.as_mut_ptr(), &mut len) } != 0;
    ok.then(|| String::from_utf16_lossy(&name[..len as usize]))
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn system_host_name() -> Option<String> {
    let mut name = [0u8; 256];
    // SAFETY: `gethostname` writes at most `name.len()` bytes into `name`.
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return None;
    }
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    std::str::from_utf8(&name[..end]).ok().map(str::to_owned)
}

#[cfg(not(any(windows, unix)))]
fn system_host_name() -> Option<String> {
    None
}

fn exporter() -> Option<&'static Sender<QueuedSpan>> {
    static OUT: OnceLock<Sender<QueuedSpan>> = OnceLock::new();
    if let Some(tx) = OUT.get() {
        return Some(tx);
    }
    init_exporter(&OUT, CONFIG.get()?)
}

#[cold]
#[inline(never)]
fn init_exporter(out: &'static OnceLock<Sender<QueuedSpan>>, cfg: &'static Exporter) -> Option<&'static Sender<QueuedSpan>> {
    static OUT_INIT: Mutex<()> = Mutex::new(());
    static ALWAYS_RETRY_AT_MS: AtomicU64 = AtomicU64::new(0);
    let (to, gated) = match cfg.target {
        Target::Off => return None,
        Target::Always(to) => (to, false),
        Target::WhenListening(to) => (to, true),
    };
    if !gated {
        let retry_at = ALWAYS_RETRY_AT_MS.load(Ordering::Acquire);
        if retry_at > 0 && monotonic_ms() < retry_at {
            return None;
        }
    }
    let _guard = OUT_INIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(tx) = out.get() {
        return Some(tx);
    }
    if gated {
        current_generation_if_up()?;
    } else {
        let retry_at = ALWAYS_RETRY_AT_MS.load(Ordering::Acquire);
        if retry_at > 0 && monotonic_ms() < retry_at {
            return None;
        }
    }
    let (service, version) = (cfg.service, cfg.version);
    let (send, spans) = channel::<QueuedSpan>();
    let spawned = std::thread::Builder::new().name("otel-export".into()).spawn(move || {
        // Resolve once on the exporter, never in the UI's per-span path.
        let host = host_name();
        let mut resource = vec![
            json!({"key": "service.name", "value": {"stringValue": service}}),
            json!({"key": "service.version", "value": {"stringValue": version}}),
            json!({"key": "process.pid", "value": {"intValue": std::process::id().to_string()}}),
        ];
        if let Some(host) = host { resource.push(json!({"key": "host.name", "value": {"stringValue": host}})); }
        while let Ok((first_epoch, first)) = spans.recv() {
            let epoch = if gated {
                let Some(epoch) = current_generation_if_up() else { continue };
                if first_epoch != epoch {
                    continue;
                }
                epoch
            } else {
                0
            };
            // A short wait gathers one trace's spans into one request.
            std::thread::sleep(Duration::from_millis(200));
            let batch: Vec<Value> = if gated {
                std::iter::once(first)
                    .chain(spans.try_iter().filter_map(|(item_epoch, span)| (item_epoch == epoch).then_some(span)))
                    .collect()
            } else {
                std::iter::once(first).chain(spans.try_iter().map(|(_, span)| span)).collect()
            };
            let body = json!({"resourceSpans": [{
                "resource": {"attributes": resource},
                "scopeSpans": [{"scope": {"name": service}, "spans": batch}],
            }]});
            let sent = post(to, &body.to_string());
            if gated && !sent {
                step_probe(ProbeEvent::PostFailed { now_ms: monotonic_ms() });
            }
        }
    });
    if spawned.is_ok() {
        return Some(out.get_or_init(|| send));
    }
    let now_ms = monotonic_ms();
    if gated {
        step_probe(ProbeEvent::SpawnFailed { now_ms });
    } else {
        ALWAYS_RETRY_AT_MS.store(now_ms.saturating_add(PROBE_COOLDOWN_MS), Ordering::Release);
    }
    None
}

/// One HTTP/1.1 POST on loopback; returns `false` and drops the batch when connecting or writing fails.
fn post(to: SocketAddr, body: &str) -> bool {
    use std::io::{Read as _, Write as _};
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&to, Duration::from_millis(250)) else { return false };
    s.set_write_timeout(Some(Duration::from_secs(2))).ok();
    s.set_read_timeout(Some(Duration::from_secs(2))).ok();
    let head = format!("POST {PATH} HTTP/1.1\r\nHost: {to}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    if s.write_all(head.as_bytes()).and_then(|_| s.write_all(body.as_bytes())).is_ok() {
        // Best-effort single-packet response drain before closing the loopback socket; byte count is unused.
        #[allow(clippy::unused_io_amount)]
        s.read(&mut [0; 256]).ok();
        return true;
    }
    false
}

