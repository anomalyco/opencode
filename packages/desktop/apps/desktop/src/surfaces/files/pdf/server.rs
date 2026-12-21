//! Ephemeral loopback-only (`127.0.0.1:0`) HTTP/1.1 byte server for inline Files-pane PDF
//! previews.
//!
//! Security properties:
//! - Binds strictly to `127.0.0.1:0` (OS-assigned loopback port), lazily started on first PDF open.
//! - Each preview receives a fresh 128-bit CSPRNG hex token bound to its exact `/{token}/{safe_name}`
//!   path, verified in constant time and revoked immediately on reload, tab close, session forget,
//!   or window close (dropping its `Arc<[u8]>`).
//! - Validates `Host: 127.0.0.1:<port>` (blocking DNS rebinding) and rejects `Sec-Fetch-Site: cross-site`
//!   or cross-origin `Origin` headers with `403 Forbidden`.
//! - Serves `GET`/`HEAD` with RFC 7233 single byte ranges (`206`/`416`), `Content-Type: application/pdf`,
//!   `Content-Disposition: inline`, `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`,
//!   `Referrer-Policy: no-referrer`, and `Cross-Origin-Resource-Policy: same-origin` so Chromium
//!   hands bytes strictly to its built-in PDF viewer and never sniffs HTML/JS.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_CONCURRENT_CONNS: usize = 16;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

struct PdfEntry {
    safe_name: String,
    bytes: Arc<[u8]>,
}

pub(super) struct PdfHttpServer {
    port: u16,
    entries: Arc<RwLock<HashMap<String, PdfEntry>>>,
}

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

static SERVER: OnceLock<Result<Arc<PdfHttpServer>, String>> = OnceLock::new();

impl PdfHttpServer {
    /// Returns the process-wide lazy loopback PDF server, binding `127.0.0.1:0` on first use.
    pub(super) fn global() -> Result<Arc<Self>, String> {
        SERVER.get_or_init(Self::start).clone()
    }

    /// Approximate heap bytes retained by the loopback PDF preview server when already started,
    /// counting `PdfEntry::bytes` only when exclusively owned here so bytes shared with
    /// `SessionFiles::pdfs` are never double-counted.
    #[cfg(feature = "perf-monitor")]
    pub(super) fn estimated_bytes_if_started() -> usize {
        let Some(Ok(srv)) = SERVER.get() else {
            return 0;
        };
        let Ok(map) = srv.entries.try_read() else {
            return 0;
        };
        let mut total = map
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, PdfEntry)>() + 1);
        for (tok, entry) in map.iter() {
            total = total
                .saturating_add(tok.capacity())
                .saturating_add(entry.safe_name.capacity());
            if Arc::strong_count(&entry.bytes) == 1 {
                total = total.saturating_add(entry.bytes.len());
            }
        }
        total
    }

    fn start() -> Result<Arc<Self>, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed to start local PDF preview server: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to read local PDF preview port: {e}"))?
            .port();
        let entries: Arc<RwLock<HashMap<String, PdfEntry>>> = Arc::new(RwLock::new(HashMap::new()));
        let accept_entries = Arc::clone(&entries);
        let active_conns = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("files-pdf-http".into())
            .spawn(move || accept_loop(listener, port, accept_entries, active_conns))
            .map_err(|e| format!("Failed to spawn PDF preview listener: {e}"))?;
        Ok(Arc::new(Self { port, entries }))
    }

    /// Registers `bytes` under a fresh 128-bit random token and returns `(token, loopback_url)`.
    pub(super) fn register(&self, bytes: Arc<[u8]>, path: &str) -> Result<(String, String), String> {
        let token = random_token()?;
        let safe_name = safe_url_filename(path);
        let url = format!("http://127.0.0.1:{}/{token}/{safe_name}", self.port);
        self.entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(token.clone(), PdfEntry { safe_name, bytes });
        Ok((token, url))
    }

    /// Returns `true` when `token` is still registered with the same sanitized filename and bytes.
    /// When the contents match a distinct `Arc<[u8]>` allocation (e.g. an unchanged disk reread),
    /// swaps the stored handle to share `bytes` so the duplicate allocation drops immediately.
    pub(super) fn refresh_matching_entry(&self, token: &str, path: &str, bytes: &Arc<[u8]>) -> bool {
        if token.is_empty() {
            return false;
        }
        let safe_name = safe_url_filename(path);
        let old = {
            let map = self.entries.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = map.get(token) else {
                return false;
            };
            if entry.safe_name != safe_name || entry.bytes.len() != bytes.len() {
                return false;
            }
            if Arc::ptr_eq(&entry.bytes, bytes) {
                return true;
            }
            Arc::clone(&entry.bytes)
        };
        let (prev, next): (&[u8], &[u8]) = (&old, bytes);
        if prev != next {
            return false;
        }
        let mut map = self.entries.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = map.get_mut(token) else {
            return false;
        };
        if entry.safe_name != safe_name || !Arc::ptr_eq(&entry.bytes, &old) {
            return false;
        }
        entry.bytes = Arc::clone(bytes);
        true
    }

    /// Returns `true` when `url` targets this server's exact `http://127.0.0.1:<port>` origin.
    pub(super) fn is_own_url(&self, url: &str) -> bool {
        const PREFIX: &[u8] = b"http://127.0.0.1:";
        let bytes = url.trim().as_bytes();
        let Some(head) = bytes.get(..PREFIX.len()) else {
            return false;
        };
        if !head.eq_ignore_ascii_case(PREFIX) {
            return false;
        }
        let rest = &bytes[PREFIX.len()..];
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 || rest[0] == b'0' {
            return false;
        }
        let Ok(port_str) = std::str::from_utf8(&rest[..digits]) else {
            return false;
        };
        port_str.parse::<u16>() == Ok(self.port)
            && matches!(rest.get(digits), None | Some(b'/' | b'?' | b'#'))
    }

    /// Returns `true` when the loopback PDF server is running and `url` targets its origin.
    pub(super) fn is_own_url_if_started(url: &str) -> bool {
        SERVER.get().is_some_and(|r| r.as_ref().is_ok_and(|s| s.is_own_url(url)))
    }

    /// Immediately revokes `token`, dropping its `Arc<[u8]>` reference.
    pub(super) fn revoke(&self, token: &str) {
        if token.is_empty() {
            return;
        }
        self.entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(token);
    }
}

fn accept_loop(
    listener: TcpListener,
    port: u16,
    entries: Arc<RwLock<HashMap<String, PdfEntry>>>,
    active_conns: Arc<AtomicUsize>,
) {
    for incoming in listener.incoming() {
        let Ok(stream) = incoming else { continue };
        let prev = active_conns.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_CONCURRENT_CONNS {
            active_conns.fetch_sub(1, Ordering::AcqRel);
            drop(stream);
            continue;
        }
        let entries = Arc::clone(&entries);
        let guard = ConnGuard(Arc::clone(&active_conns));
        drop(
            std::thread::Builder::new()
                .name("files-pdf-conn".into())
                .spawn(move || {
                    let _guard = guard;
                    handle_connection(stream, port, &entries);
                }),
        );
    }
}

fn handle_connection(
    mut stream: TcpStream,
    port: u16,
    entries: &RwLock<HashMap<String, PdfEntry>>,
) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let Some(req_bytes) = read_http_head(&mut stream) else {
        return;
    };
    let Ok(head) = std::str::from_utf8(&req_bytes) else {
        write_status(&mut stream, "400 Bad Request", None);
        return;
    };
    let mut lines = head.split("\r\n");
    let Some(req_line) = lines.next() else {
        write_status(&mut stream, "400 Bad Request", None);
        return;
    };
    let mut parts = req_line.split_ascii_whitespace();
    let (Some(method), Some(target), Some(_version)) = (parts.next(), parts.next(), parts.next()) else {
        write_status(&mut stream, "400 Bad Request", None);
        return;
    };
    let is_head = match method {
        "GET" => false,
        "HEAD" => true,
        _ => {
            write_status(&mut stream, "405 Method Not Allowed", None);
            return;
        }
    };
    // One allocation: the expected `Host` is the origin without its `http://` scheme.
    let expected_origin = format!("http://127.0.0.1:{port}");
    let expected_host = &expected_origin["http://".len()..];
    let mut host_count = 0usize;
    let mut host_valid = true;
    let mut forbidden = false;
    let mut range_header: Option<&str> = None;
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key.eq_ignore_ascii_case("host") {
            host_count += 1;
            host_valid &= val == expected_host;
        } else if key.eq_ignore_ascii_case("sec-fetch-site") {
            forbidden |= val.eq_ignore_ascii_case("cross-site");
        } else if key.eq_ignore_ascii_case("origin") {
            forbidden |= !val.eq_ignore_ascii_case(&expected_origin);
        } else if key.eq_ignore_ascii_case("range") && range_header.is_none() {
            range_header = Some(val);
        }
    }
    if host_count != 1 || !host_valid || forbidden {
        write_status(&mut stream, "403 Forbidden", None);
        return;
    }
    let path_only = target.split(['?', '#']).next().unwrap_or("");
    let Some((req_token, req_name)) = path_only.strip_prefix('/').and_then(|rest| rest.split_once('/')) else {
        write_status(&mut stream, "404 Not Found", None);
        return;
    };
    if req_token.len() != 32
        || !req_token.bytes().all(|b| b.is_ascii_hexdigit())
        || req_name.is_empty()
        || req_name.contains('/')
    {
        write_status(&mut stream, "404 Not Found", None);
        return;
    }
    let Some(bytes) = lookup_entry(entries, req_token, req_name) else {
        write_status(&mut stream, "404 Not Found", None);
        return;
    };
    let total = bytes.len();
    match parse_single_range(range_header, total) {
        RangeOutcome::Full => {
            write_pdf_headers(&mut stream, "200 OK", total, None);
            if !is_head {
                stream.write_all(&bytes).ok();
            }
        }
        RangeOutcome::Partial(start, end) => {
            let slice = &bytes[start..=end];
            let cr = format!("bytes {start}-{end}/{total}");
            write_pdf_headers(&mut stream, "206 Partial Content", slice.len(), Some(&cr));
            if !is_head {
                stream.write_all(slice).ok();
            }
        }
        RangeOutcome::Unsatisfiable => {
            let cr = format!("bytes */{total}");
            write_status(&mut stream, "416 Range Not Satisfiable", Some(&cr));
        }
    }
    stream.flush().ok();
}

fn lookup_entry(
    entries: &RwLock<HashMap<String, PdfEntry>>,
    req_token: &str,
    req_name: &str,
) -> Option<Arc<[u8]>> {
    let map = entries
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut matched: Option<Arc<[u8]>> = None;
    for (token, entry) in map.iter() {
        if ct_eq(token.as_bytes(), req_token.as_bytes()) && entry.safe_name == req_name {
            matched = Some(Arc::clone(&entry.bytes));
        }
    }
    matched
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

enum RangeOutcome {
    Full,
    Partial(usize, usize),
    Unsatisfiable,
}

fn parse_single_range(raw: Option<&str>, total: usize) -> RangeOutcome {
    let Some(header) = raw else {
        return RangeOutcome::Full;
    };
    let Some(spec) = header
        .as_bytes()
        .get(..6)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"bytes="))
        .then(|| header[6..].trim())
    else {
        return RangeOutcome::Full;
    };
    if spec.contains(',') {
        return RangeOutcome::Full;
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return RangeOutcome::Unsatisfiable;
    };
    if total == 0 {
        return RangeOutcome::Unsatisfiable;
    }
    let (start_s, end_s) = (start_s.trim(), end_s.trim());
    if start_s.is_empty() {
        let Ok(suffix) = end_s.parse::<usize>() else {
            return RangeOutcome::Unsatisfiable;
        };
        if suffix == 0 {
            return RangeOutcome::Unsatisfiable;
        }
        let start = total.saturating_sub(suffix);
        return RangeOutcome::Partial(start, total - 1);
    }
    let Ok(start) = start_s.parse::<usize>() else {
        return RangeOutcome::Unsatisfiable;
    };
    if start >= total {
        return RangeOutcome::Unsatisfiable;
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        let Ok(e) = end_s.parse::<usize>() else {
            return RangeOutcome::Unsatisfiable;
        };
        if e < start {
            return RangeOutcome::Unsatisfiable;
        }
        e.min(total - 1)
    };
    RangeOutcome::Partial(start, end)
}

fn read_http_head(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 512];
    while buf.len() < MAX_HEADER_BYTES {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            buf.truncate(end);
            return Some(buf);
        }
    }
    None
}

fn write_pdf_headers(stream: &mut TcpStream, status: &str, len: usize, content_range: Option<&str>) {
    let mut out = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: application/pdf\r\n\
         Content-Disposition: inline\r\n\
         Accept-Ranges: bytes\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         Content-Length: {len}\r\n\
         Connection: close\r\n"
    );
    push_content_range(&mut out, content_range);
    out.push_str("\r\n");
    stream.write_all(out.as_bytes()).ok();
}

fn write_status(stream: &mut TcpStream, status: &str, content_range: Option<&str>) {
    let mut out = format!(
        "HTTP/1.1 {status}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cache-Control: no-store\r\n\
         Content-Length: 0\r\n\
         Connection: close\r\n"
    );
    push_content_range(&mut out, content_range);
    out.push_str("\r\n");
    stream.write_all(out.as_bytes()).ok();
}

/// Appends `Content-Range: <cr>\r\n` in place (no intermediate `format!` String).
fn push_content_range(out: &mut String, content_range: Option<&str>) {
    if let Some(cr) = content_range {
        out.push_str("Content-Range: ");
        out.push_str(cr);
        out.push_str("\r\n");
    }
}

fn random_token() -> Result<String, String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).map_err(|e| format!("Failed to generate preview token: {e}"))?;
    // Nibble LUT: no `fmt` machinery and no discarded `fmt::Result`.
    let mut hex = String::with_capacity(32);
    for byte in raw {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(hex)
}

/// ASCII case-insensitive suffix test on bytes (no lowercased copy of `s`).
fn ends_with_ignore_ascii_case(s: &str, suffix: &str) -> bool {
    let (s, suffix) = (s.as_bytes(), suffix.as_bytes());
    s.len() >= suffix.len() && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

fn safe_url_filename(path: &str) -> String {
    let base = opencode_kit::path::basename(path);
    let mut clean: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(96)
        .collect();
    if clean.is_empty() || clean.starts_with('.') {
        clean = "document.pdf".into();
    } else if !ends_with_ignore_ascii_case(&clean, ".pdf") {
        clean.push_str(".pdf");
    }
    clean
}

/// Tracks an in-flight async navigation away from a prior URL so `poll` waits for commit instead
/// of re-navigating or routing the stale URL externally, plus a single retry if the engine drops
/// the navigation without reporting `load_error` (e.g. `ERR_ABORTED`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in super::super) enum PendingNav {
    #[default]
    Idle,
    Awaiting { from: String, retries: u8 },
}

impl PendingNav {
    #[cfg(feature = "perf-monitor")]
    pub(super) fn capacity(&self) -> usize {
        match self {
            Self::Idle => 0,
            Self::Awaiting { from, .. } => from.capacity(),
        }
    }

    pub(super) fn note_retry(&mut self) {
        if let Self::Awaiting { retries, .. } = self {
            *retries = retries.saturating_add(1);
        }
    }

    pub(super) fn reset_retries(&mut self) {
        if let Self::Awaiting { retries, .. } = self {
            *retries = 0;
        }
    }

    /// Resolves the prior URL to track after `sync_preview` rotates the preview URL and navigates
    /// an existing tab: preserves an existing `from` that still matches `nav_from` (including an
    /// in-flight external-link snap-back so it is not routed twice), and otherwise tracks
    /// `nav_from` when recovering from a load error or when it belongs to `srv`'s own origin so a
    /// newly clicked external link is still routed once.
    pub(super) fn resolve_reload_from(
        &self,
        nav_from: Option<String>,
        srv: &PdfHttpServer,
        recovering: bool,
    ) -> Option<String> {
        let from = nav_from?;
        if let Self::Awaiting { from: prev, .. } = self
            && !is_drifted_url(&from, prev)
        {
            return Some(prev.clone());
        }
        (recovering || srv.is_own_url(&from)).then_some(from)
    }

    pub(super) fn classify(&self, current: &str, own_url: &str, loading: bool, has_load_error: bool) -> UrlDrift {
        let (from, retries) = match self {
            Self::Idle => (None, 0),
            Self::Awaiting { from, retries } => (Some(from.as_str()), *retries),
        };
        classify_url(current, own_url, from, retries, loading, has_load_error)
    }

    pub(super) fn is_stalled(&self, current: &str, own_url: &str, loading: bool) -> bool {
        let Self::Awaiting { from, .. } = self else { return false };
        classify_url(current, own_url, Some(from.as_str()), 0, loading, false) == UrlDrift::RetryPending
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PdfPollStamp {
    pub(super) rev: u64,
    pub(super) status_seq: u64,
    pub(super) tabs_seq: u64,
    pub(super) mock: bool,
    pub(super) can_open: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum UrlDrift {
    Settled,
    Awaiting,
    ClearPending,
    RetryPending,
    Drifted,
}

impl UrlDrift {
    pub(super) fn needs_poll(self) -> bool {
        matches!(self, Self::ClearPending | Self::RetryPending | Self::Drifted)
    }

    pub(super) fn nav_action(self, current: &str) -> Option<Option<String>> {
        match self {
            Self::Drifted => Some(Some(current.to_owned())),
            Self::RetryPending => Some(None),
            Self::Settled | Self::Awaiting | Self::ClearPending => None,
        }
    }
}

pub(super) fn surface_key(sid: &str, path: &str) -> String {
    ["files-pdf-", sid, "-", path].concat()
}

fn strip_fragment(url: &str) -> &str {
    let trimmed = url.trim();
    trimmed.split_once('#').map_or(trimmed, |(base, _)| base)
}

pub(super) fn is_drifted_url(current: &str, own_url: &str) -> bool {
    let t = current.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("about:blank") || strip_fragment(t) == strip_fragment(own_url) {
        return false;
    }
    if t.len() >= 51
        && t.as_bytes()[..51].eq_ignore_ascii_case(b"chrome-extension://mhjfbmdgcfjbbpaeojofohoefgiehjai")
    {
        return false;
    }
    true
}

fn classify_url(
    current: &str,
    own_url: &str,
    pending_from: Option<&str>,
    pending_retries: u8,
    loading: bool,
    has_load_error: bool,
) -> UrlDrift {
    if !is_drifted_url(current, own_url) {
        return if pending_from.is_some() { UrlDrift::ClearPending } else { UrlDrift::Settled };
    }
    if has_load_error {
        return match (loading, pending_from.is_some()) {
            (false, true) => UrlDrift::ClearPending,
            (true, true) => UrlDrift::Awaiting,
            (_, false) => UrlDrift::Settled,
        };
    }
    if pending_from.is_some_and(|prev| !is_drifted_url(current, prev)) {
        if !loading && pending_retries < 1 {
            UrlDrift::RetryPending
        } else {
            UrlDrift::Awaiting
        }
    } else {
        UrlDrift::Drifted
    }
}

/// Returns `current` without its `#fragment` when an async navigation to `target` has not yet
/// updated the tab's reported URL, so `poll` waits for commit instead of routing the stale URL.
pub(super) fn pending_from_url(current: &str, target: &str) -> Option<String> {
    if !is_drifted_url(current, target) {
        return None;
    }
    let base = strip_fragment(current);
    (!base.is_empty()).then(|| base.to_owned())
}