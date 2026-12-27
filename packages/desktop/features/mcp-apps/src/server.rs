//! Ephemeral loopback-only (`127.0.0.1:0`) HTTP/1.1 + SSE wrapper server for sandboxed MCP App
//! views (mirroring the security model of `surfaces/files/pdf/server.rs`).
//!
//! Security properties:
//! - Binds strictly to `127.0.0.1:0`, started lazily on first ready MCP App document.
//! - Every view gets a fresh 128-bit CSPRNG hex token verified in constant time and revoked
//!   immediately on close, retry, eviction, session forget, or window close.
//! - Validates a single exact `Host: 127.0.0.1:<port>` header (blocks DNS rebinding).
//! - Rejects cross-site `Sec-Fetch-Site` and any `Origin` != `http://127.0.0.1:<port>` (including
//!   `Origin: null` from the opaque-origin sandboxed iframe).
//! - Requires `Sec-Fetch-Site: same-origin` on `/doc`, `/events`, and `/msg`, and requires the
//!   custom header `X-OpenCode-Mcp-App: 1` on `/doc` and `/msg`.
//! - Serves 100% static trusted HTML on `/host` (zero untrusted interpolation) with
//!   `Content-Security-Policy: frame-ancestors 'none'` (omitting `default-src` so the parent CSP
//!   does not override/block the `srcdoc` iframe's own `<meta>` CSP policy).

use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::protocol::MAX_MSG_BYTES;

const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_SHORT_CONNS: usize = 64;
const MAX_SSE_CONNS: usize = 32;
const MAX_OUTBOUND_QUEUE: usize = 256;
const MAX_INBOUND_QUEUE: usize = 512;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const SSE_REAP_TIMEOUT: Duration = Duration::from_millis(250);

/// Static wrapper shell hosting the untrusted MCP App inside an opaque-origin `srcdoc` iframe.
const HOST_HTML: &[u8] = br#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
html,body,iframe{margin:0;padding:0;width:100%;height:100%;border:0;overflow:hidden;display:block;background:transparent;}
</style>
</head>
<body>
<iframe id="f" sandbox="allow-scripts allow-forms" referrerpolicy="no-referrer" allow="camera 'none'; microphone 'none'; geolocation 'none'; display-capture 'none'; clipboard-read 'none'; clipboard-write 'none'; usb 'none'; serial 'none'; hid 'none'; bluetooth 'none'"></iframe>
<script>
(() => {
  const f = document.getElementById("f");
  const tz = () => {
    try { return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC"; }
    catch { return "UTC"; }
  };
  const send = (message) => {
    if (!message || typeof message !== "object") return;
    fetch("./msg", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-OpenCode-Mcp-App": "1" },
      body: JSON.stringify({ message, timeZone: tz() }),
    }).catch(() => {});
  };
  window.addEventListener("message", (event) => {
    if (!f || event.source !== f.contentWindow) return;
    send(event.data);
  });
  const applyBg = (theme, color) => {
    document.documentElement.style.colorScheme = theme === "dark" ? "dark" : "light";
    if (color) {
      document.documentElement.style.background = color;
      document.body.style.background = color;
    }
  };
  const es = new EventSource("./events");
  es.onmessage = (event) => {
    let pkt;
    try { pkt = JSON.parse(event.data); } catch { return; }
    if (pkt.kind === "bg") {
      applyBg(pkt.theme, pkt.color);
      return;
    }
    if (pkt.kind === "rpc" && f && f.contentWindow) {
      f.contentWindow.postMessage(pkt.data, "*");
    }
  };
  fetch("./doc", { headers: { "X-OpenCode-Mcp-App": "1" } })
    .then((r) => (r.ok ? r.text() : Promise.reject(new Error(String(r.status)))))
    .then((html) => { f.srcdoc = html; })
    .catch(() => {});
})();
</script>
</body>
</html>
"#;

/// Inbound JSON-RPC envelope posted by a wrapper page to `POST /<token>/msg`.
pub struct InboundPacket {
    pub token: String,
    pub message: Value,
    pub time_zone: String,
}

struct SseProbe { pending: Mutex<usize>, done: Condvar }

struct ProbeTicket(Arc<SseProbe>);

impl Drop for ProbeTicket {
    fn drop(&mut self) {
        let mut pending = self.0.pending.lock().unwrap_or_else(PoisonError::into_inner);
        *pending = pending.saturating_sub(1);
        if *pending == 0 { self.0.done.notify_all(); }
    }
}

struct ActiveReapGuard<'a> { slot: &'a Mutex<Option<Arc<SseProbe>>>, probe: Arc<SseProbe> }

impl Drop for ActiveReapGuard<'_> {
    fn drop(&mut self) {
        let mut active = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if active.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &self.probe)) {
            *active = None;
        }
    }
}

fn wait_probe(probe: &SseProbe, deadline: Instant) {
    let mut pending = probe.pending.lock().unwrap_or_else(PoisonError::into_inner);
    while *pending > 0 {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() { break; }
        let (next, wait) = probe.done.wait_timeout(pending, rem)
            .unwrap_or_else(PoisonError::into_inner);
        pending = next;
        if wait.timed_out() { break; }
    }
}

struct OutboundState {
    revoked: bool,
    sse_active: bool,
    sse_gen: u64,
    probe: Option<ProbeTicket>,
    queue: VecDeque<String>,
}

struct ViewChannel {
    doc_html: Arc<str>,
    outbound: Mutex<OutboundState>,
    notify: Condvar,
}

struct Shared {
    port: u16,
    entries: RwLock<HashMap<String, Arc<ViewChannel>>>,
    inbound: Mutex<VecDeque<InboundPacket>>,
    inbound_count: AtomicUsize,
    short_conns: AtomicUsize,
    sse_conns: AtomicUsize,
    active_reap: Mutex<Option<Arc<SseProbe>>>,
    waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Shared {
    fn wake(&self) {
        let guard = self.waker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(w) = guard.as_ref() {
            w();
        }
    }

    fn lookup(&self, token: &str) -> Option<Arc<ViewChannel>> {
        if token.len() != 32 {
            return None;
        }
        let map = self.entries.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        for (stored, ch) in map.iter() {
            if ct_eq(stored.as_bytes(), token.as_bytes()) {
                return Some(Arc::clone(ch));
            }
        }
        None
    }

    fn acquire_sse_slot(&self) -> Option<CounterGuard<'_>> {
        if let Some(guard) = self.try_acquire_sse_slot() {
            return Some(guard);
        }
        let deadline = Instant::now() + SSE_REAP_TIMEOUT;
        self.reap_closed_sse(deadline);
        self.try_acquire_sse_slot()
    }

    fn try_acquire_sse_slot(&self) -> Option<CounterGuard<'_>> {
        if self.sse_conns.fetch_add(1, Ordering::AcqRel) < MAX_SSE_CONNS {
            return Some(CounterGuard(&self.sse_conns));
        }
        self.sse_conns.fetch_sub(1, Ordering::AcqRel);
        None
    }

    /// Coalesces one active-SSE probe pass when the pool is full so detached or crashed peers stuck
    /// in `CLOSE_WAIT` (such as after `evict_hidden_tabs` or `on_engine_tab_closed`, which keep
    /// tokens unrevoked) exit without periodic keepalive pings or stacking multiple waits.
    fn reap_closed_sse(&self, deadline: Instant) {
        let (probe, is_leader) = {
            let mut active = self.active_reap.lock().unwrap_or_else(PoisonError::into_inner);
            if self.sse_conns.load(Ordering::Acquire) < MAX_SSE_CONNS { return; }
            if let Some(existing) = active.as_ref() {
                (Arc::clone(existing), false)
            } else {
                // Hold 1 ticket while arming so followers cannot see `pending == 0` early.
                let fresh = Arc::new(SseProbe { pending: Mutex::new(1), done: Condvar::new() });
                *active = Some(Arc::clone(&fresh));
                (fresh, true)
            }
        };
        if !is_leader {
            wait_probe(&probe, deadline);
            return;
        }
        let _active_guard =
            ActiveReapGuard { slot: &self.active_reap, probe: Arc::clone(&probe) };
        let arming = ProbeTicket(Arc::clone(&probe));
        let channels: Vec<Arc<ViewChannel>> = self.entries.read()
            .unwrap_or_else(PoisonError::into_inner).values().cloned().collect();
        for ch in channels {
            let prev = {
                let mut st = ch.outbound.lock().unwrap_or_else(PoisonError::into_inner);
                if st.revoked || !st.sse_active {
                    continue;
                }
                *probe.pending.lock().unwrap_or_else(PoisonError::into_inner) += 1;
                let prev = st.probe.replace(ProbeTicket(Arc::clone(&probe)));
                ch.notify.notify_all();
                prev
            };
            drop(prev);
        }
        drop(arming);
        wait_probe(&probe, deadline);
    }
}

pub struct McpAppHttpServer {
    shared: Arc<Shared>,
}

struct CounterGuard<'a>(&'a AtomicUsize);

impl Drop for CounterGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct SseSlot<'a> { guard: Option<CounterGuard<'a>>, ch: &'a ViewChannel, generation: u64 }

impl Drop for SseSlot<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        let prev = {
            let mut st = self.ch.outbound.lock().unwrap_or_else(PoisonError::into_inner);
            if st.sse_gen != self.generation { return; }
            st.sse_active = false;
            st.probe.take()
        };
        drop(prev);
    }
}

static SERVER: OnceLock<Result<Arc<McpAppHttpServer>, String>> = OnceLock::new();

impl McpAppHttpServer {
    pub fn global() -> Result<Arc<Self>, String> {
        SERVER.get_or_init(Self::start).clone()
    }

    pub fn try_global() -> Option<Arc<Self>> {
        SERVER.get().and_then(|r| r.as_ref().ok().cloned())
    }

    pub fn set_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        let mut guard = self.shared.waker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(waker);
    }

    pub fn has_inbound() -> bool {
        Self::try_global().is_some_and(|s| s.shared.inbound_count.load(Ordering::Acquire) > 0)
    }

    pub fn drain_inbound() -> Vec<InboundPacket> {
        let Some(srv) = Self::try_global() else {
            return Vec::new();
        };
        if srv.shared.inbound_count.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        let mut guard = srv.shared.inbound.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let out: Vec<InboundPacket> = guard.drain(..).collect();
        srv.shared.inbound_count.store(0, Ordering::Release);
        if guard.capacity() > 64 {
            guard.shrink_to(32);
        }
        out
    }

    fn start() -> Result<Arc<Self>, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed to start local MCP App server: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to read local MCP App port: {e}"))?
            .port();
        let shared = Arc::new(Shared {
            port,
            entries: RwLock::new(HashMap::new()),
            inbound: Mutex::new(VecDeque::new()),
            inbound_count: AtomicUsize::new(0),
            short_conns: AtomicUsize::new(0),
            sse_conns: AtomicUsize::new(0),
            active_reap: Mutex::new(None),
            waker: Mutex::new(None),
        });
        let accept_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("mcp-app-http".into())
            .spawn(move || accept_loop(listener, accept_shared))
            .map_err(|e| format!("Failed to spawn MCP App listener: {e}"))?;
        Ok(Arc::new(Self { shared }))
    }

    /// Registers a prepared view document under a fresh 128-bit random token, queueing its initial
    /// theme background packet so the SSE stream applies it immediately upon connecting.
    pub fn register(&self, doc_html: &str, dark: bool, bg_hex: &str) -> Result<(String, String), String> {
        let token = random_token()?;
        let url = format!("http://127.0.0.1:{}/{token}/host", self.shared.port);
        let mut queue = VecDeque::with_capacity(8);
        if let Ok(line) = serde_json::to_string(&bg_packet(dark, bg_hex)) {
            queue.push_back(line);
        }
        let ch = Arc::new(ViewChannel {
            doc_html: Arc::from(doc_html),
            outbound: Mutex::new(OutboundState {
                revoked: false,
                sse_active: false,
                sse_gen: 0,
                probe: None,
                queue,
            }),
            notify: Condvar::new(),
        });
        let mut map = self.shared.entries.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        map.insert(token.clone(), ch);
        Ok((token, url))
    }

    pub fn push_rpc(&self, token: &str, data: &Value) {
        self.push_packet(token, &json!({ "kind": "rpc", "data": data }));
    }

    pub fn push_bg(&self, token: &str, dark: bool, bg_hex: &str) {
        self.push_packet(token, &bg_packet(dark, bg_hex));
    }

    fn push_packet(&self, token: &str, packet: &Value) {
        let Some(ch) = self.shared.lookup(token) else {
            return;
        };
        let Ok(line) = serde_json::to_string(packet) else {
            return;
        };
        let mut state = ch.outbound.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.revoked {
            return;
        }
        if state.queue.len() >= MAX_OUTBOUND_QUEUE {
            state.queue.pop_front();
        }
        state.queue.push_back(line);
        ch.notify.notify_all();
    }

    pub fn revoke(&self, token: &str) {
        if token.is_empty() {
            return;
        }
        let removed = {
            let mut map = self.shared.entries.write().unwrap_or_else(std::sync::PoisonError::into_inner);
            let item = map.remove(token);
            if map.capacity() > 32 && map.len() * 2 < map.capacity() {
                let target = map.len().max(16);
                map.shrink_to(target);
            }
            item
        };
        if let Some(ch) = removed {
            let mut state = ch.outbound.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.revoked = true;
            state.queue.clear();
            ch.notify.notify_all();
        }
    }

    #[cfg(feature = "perf-monitor")]
    pub fn estimated_bytes_if_started() -> usize {
        let Some(srv) = Self::try_global() else {
            return 0;
        };
        let Ok(map) = srv.shared.entries.try_read() else {
            return 0;
        };
        let mut total = map.capacity() * (std::mem::size_of::<(String, Arc<ViewChannel>)>() + 1);
        for (tok, ch) in map.iter() {
            total = total.saturating_add(tok.capacity()).saturating_add(ch.doc_html.len());
            if let Ok(st) = ch.outbound.try_lock() {
                total = total.saturating_add(st.queue.iter().map(String::capacity).sum::<usize>());
            }
        }
        total
    }
}

fn bg_packet(dark: bool, bg_hex: &str) -> Value {
    json!({
        "kind": "bg",
        "theme": if dark { "dark" } else { "light" },
        "color": bg_hex,
    })
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>) {
    for incoming in listener.incoming() {
        let Ok(stream) = incoming else { continue };
        let prev = shared.short_conns.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_SHORT_CONNS {
            shared.short_conns.fetch_sub(1, Ordering::AcqRel);
            drop(stream);
            continue;
        }
        let shared = Arc::clone(&shared);
        drop(
            std::thread::Builder::new()
                .name("mcp-app-conn".into())
                .spawn(move || handle_connection(stream, &shared)),
        );
    }
}

fn handle_connection(mut stream: TcpStream, shared: &Shared) {
    let short_guard = CounterGuard(&shared.short_conns);
    drop(stream.set_read_timeout(Some(READ_TIMEOUT)));
    drop(stream.set_write_timeout(Some(WRITE_TIMEOUT)));
    let Some((head_bytes, leftover)) = read_http_head(&mut stream) else {
        return;
    };
    let Ok(head) = std::str::from_utf8(&head_bytes) else {
        write_status(&mut stream, "400 Bad Request");
        return;
    };
    let mut lines = head.split("\r\n");
    let Some(req_line) = lines.next() else {
        write_status(&mut stream, "400 Bad Request");
        return;
    };
    let mut parts = req_line.split_ascii_whitespace();
    let (Some(method), Some(target), Some(_version)) = (parts.next(), parts.next(), parts.next()) else {
        write_status(&mut stream, "400 Bad Request");
        return;
    };
    let expected_origin = format!("http://127.0.0.1:{}", shared.port);
    let expected_host = &expected_origin["http://".len()..];
    let mut host_count = 0usize;
    let mut host_valid = true;
    let mut sec_fetch_site: Option<&str> = None;
    let mut origin_forbidden = false;
    let mut has_custom_header = false;
    let mut content_length: Option<usize> = None;
    let mut bad_length = false;
    let mut has_transfer_encoding = false;
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        let key = k.trim();
        let val = v.trim();
        if key.eq_ignore_ascii_case("host") {
            host_count += 1;
            host_valid &= val == expected_host;
        } else if key.eq_ignore_ascii_case("sec-fetch-site") {
            sec_fetch_site = Some(val);
        } else if key.eq_ignore_ascii_case("origin") {
            origin_forbidden |= !val.eq_ignore_ascii_case(&expected_origin);
        } else if key.eq_ignore_ascii_case("x-opencode-mcp-app") {
            has_custom_header |= val == "1";
        } else if key.eq_ignore_ascii_case("content-length") {
            match val.parse::<usize>() {
                Ok(n) if content_length.is_none() || content_length == Some(n) => content_length = Some(n),
                _ => bad_length = true,
            }
        } else if key.eq_ignore_ascii_case("transfer-encoding") {
            has_transfer_encoding = true;
        }
    }
    if host_count != 1 || !host_valid || origin_forbidden {
        write_status(&mut stream, "403 Forbidden");
        return;
    }
    let path = target.split('?').next().unwrap_or("");
    let Some(stripped) = path.strip_prefix('/') else {
        write_status(&mut stream, "404 Not Found");
        return;
    };
    let Some((token, route)) = stripped.split_once('/') else {
        write_status(&mut stream, "404 Not Found");
        return;
    };
    let Some(ch) = shared.lookup(token) else {
        write_status(&mut stream, "404 Not Found");
        return;
    };
    let same_origin_fetch = sec_fetch_site.is_some_and(|s| s.eq_ignore_ascii_case("same-origin"));
    let host_nav_ok = sec_fetch_site.is_none()
        || same_origin_fetch
        || sec_fetch_site.is_some_and(|s| s.eq_ignore_ascii_case("none"));
    match (method, route) {
        ("GET", "host") => {
            if !host_nav_ok {
                write_status(&mut stream, "403 Forbidden");
                return;
            }
            let hdr = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: text/html; charset=utf-8\r\n\
                 Content-Security-Policy: frame-ancestors 'none'\r\n\
                 X-Content-Type-Options: nosniff\r\n\
                 Cache-Control: no-store\r\n\
                 Referrer-Policy: no-referrer\r\n\
                 Cross-Origin-Resource-Policy: same-origin\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n",
                HOST_HTML.len()
            );
            if stream.write_all(hdr.as_bytes()).is_ok() {
                drop(stream.write_all(HOST_HTML).and_then(|()| stream.flush()));
            }
        }
        ("GET", "doc") => {
            if !same_origin_fetch || !has_custom_header {
                write_status(&mut stream, "403 Forbidden");
                return;
            }
            let body = ch.doc_html.as_bytes();
            let hdr = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: text/plain; charset=utf-8\r\n\
                 X-Content-Type-Options: nosniff\r\n\
                 Cache-Control: no-store\r\n\
                 Referrer-Policy: no-referrer\r\n\
                 Cross-Origin-Resource-Policy: same-origin\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n",
                body.len()
            );
            if stream.write_all(hdr.as_bytes()).is_ok() {
                drop(stream.write_all(body).and_then(|()| stream.flush()));
            }
        }
        ("POST", "msg") => {
            if !same_origin_fetch || !has_custom_header {
                write_status(&mut stream, "403 Forbidden");
                return;
            }
            if bad_length || has_transfer_encoding {
                write_status(&mut stream, "400 Bad Request");
                return;
            }
            let Some(len) = content_length else {
                write_status(&mut stream, "411 Length Required");
                return;
            };
            if len > MAX_MSG_BYTES {
                write_status(&mut stream, "413 Payload Too Large");
                return;
            }
            let Some(body) = read_exact_body(&mut stream, leftover, len) else {
                write_status(&mut stream, "400 Bad Request");
                return;
            };
            let Some(parsed) = std::str::from_utf8(&body)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
            else {
                write_status(&mut stream, "400 Bad Request");
                return;
            };
            let Some(message) = parsed.get("message").cloned() else {
                write_status(&mut stream, "400 Bad Request");
                return;
            };
            let time_zone = parsed
                .get("timeZone")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .unwrap_or("UTC")
                .to_owned();
            let mut inbound = shared.inbound.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if inbound.len() >= MAX_INBOUND_QUEUE {
                inbound.pop_front();
            }
            inbound.push_back(InboundPacket {
                token: token.to_owned(),
                message,
                time_zone,
            });
            shared.inbound_count.store(inbound.len(), Ordering::Release);
            drop(inbound);
            shared.wake();
            write_status(&mut stream, "202 Accepted");
        }
        ("GET", "events") => {
            if !same_origin_fetch {
                write_status(&mut stream, "403 Forbidden");
                return;
            }
            // Transfer the connection slot from short-lived requests to the SSE pool so long-lived
            // streams cannot starve `POST /msg`.
            let Some(sse_guard) = shared.acquire_sse_slot() else {
                write_status(&mut stream, "503 Service Unavailable");
                return;
            };
            drop(short_guard);
            serve_sse(stream, ch, sse_guard);
        }
        _ => write_status(&mut stream, "404 Not Found"),
    }
}

fn serve_sse(mut stream: TcpStream, ch: Arc<ViewChannel>, sse_guard: CounterGuard<'_>) {
    let hdr = b"HTTP/1.1 200 OK\r\n\
                Content-Type: text/event-stream; charset=utf-8\r\n\
                Cache-Control: no-store\r\n\
                X-Content-Type-Options: nosniff\r\n\
                Referrer-Policy: no-referrer\r\n\
                Cross-Origin-Resource-Policy: same-origin\r\n\
                Connection: keep-alive\r\n\r\n: connected\n\n";
    if stream.write_all(hdr).is_err() || stream.flush().is_err() {
        return;
    }
    let my_gen = {
        let mut st = ch.outbound.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.revoked {
            return;
        }
        st.sse_gen = st.sse_gen.wrapping_add(1);
        st.sse_active = true;
        let generation = st.sse_gen;
        ch.notify.notify_all();
        generation
    };
    let slot = SseSlot { guard: Some(sse_guard), ch: &ch, generation: my_gen };
    // Loopback `127.0.0.1` has no proxy/NAT idle timeout, so sleep until an outbound packet,
    // supersession, revocation, or on-demand slot-reap probe wakes this thread.
    loop {
        let (batch, probe) = {
            let mut st = ch.outbound.lock().unwrap_or_else(PoisonError::into_inner);
            while !st.revoked && st.sse_gen == my_gen && st.queue.is_empty() && st.probe.is_none() {
                st = ch.notify.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
            if st.revoked || st.sse_gen != my_gen {
                return;
            }
            (st.queue.drain(..).collect::<Vec<String>>(), st.probe.take())
        };
        if probe.is_some() && peer_disconnected(&stream) {
            drop(slot);
            return;
        }
        drop(probe);
        if batch.is_empty() {
            continue;
        }
        for line in batch {
            if stream.write_all(b"data: ").is_err()
                || stream.write_all(line.as_bytes()).is_err()
                || stream.write_all(b"\n\n").is_err()
            {
                return;
            }
        }
        if stream.flush().is_err() {
            return;
        }
    }
}

/// Non-blocking check for whether the loopback SSE peer closed or reset its socket.
fn peer_disconnected(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() { return false; }
    let mut buf = [0u8; 1];
    let res = loop {
        match stream.peek(&mut buf) {
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            other => break other,
        }
    };
    if stream.set_nonblocking(false).is_err() { return true; }
    match res {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => e.kind() != ErrorKind::WouldBlock,
    }
}

fn read_http_head(stream: &mut TcpStream) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 512];
    while buf.len() < MAX_HEADER_BYTES {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let leftover = buf.split_off(end + 4);
            buf.truncate(end);
            return Some((buf, leftover));
        }
    }
    None
}

fn read_exact_body(stream: &mut TcpStream, mut body: Vec<u8>, len: usize) -> Option<Vec<u8>> {
    if body.len() > len {
        body.truncate(len);
        return Some(body);
    }
    body.reserve(len - body.len());
    let mut tmp = [0u8; 4096];
    while body.len() < len {
        let need = (len - body.len()).min(tmp.len());
        let n = stream.read(&mut tmp[..need]).ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    Some(body)
}

fn write_status(stream: &mut TcpStream, status: &str) {
    let out = format!(
        "HTTP/1.1 {status}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cache-Control: no-store\r\n\
         Content-Length: 0\r\n\
         Connection: close\r\n\r\n"
    );
    drop(stream.write_all(out.as_bytes()).and_then(|()| stream.flush()));
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

fn random_token() -> Result<String, String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).map_err(|e| format!("Failed to generate MCP App token: {e}"))?;
    let mut hex = String::with_capacity(32);
    for byte in raw {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(hex)
}