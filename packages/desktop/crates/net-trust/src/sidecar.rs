//! Shared release-source, trust-policy, URL resolution, and stall-watched HTTP download helpers
//! for on-demand sidecar engines (`browser-pane` and `opencode-feature-office`).

use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::Duration;

/// How long a sidecar download may send no bytes before the connection counts as gone silent.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(25);
/// Longest wall-clock time one HTTP connection may carry a sidecar archive body.
pub const BODY_LIMIT: Duration = Duration::from_secs(60 * 60);
/// Maximum sidecar release-index manifest size read into memory (1 MiB).
pub const MAX_INDEX_BYTES: u64 = 1 << 20;

/// How a sidecar archive earns its install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidecarTrust {
    Local,
    Sha256(Vec<String>),
    Publisher(String),
}

impl SidecarTrust {
    /// Parses a `local`, `sha256:<hex>[,<hex>...]`, or `publisher:<name>` trust rule.
    pub fn parse(rule: &str) -> Option<Self> {
        let rule = rule.trim();
        if rule == "local" {
            return Some(Self::Local);
        }
        if let Some(hashes) = rule.strip_prefix("sha256:") {
            let list: Vec<String> = hashes.split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| h.len() == 64).collect();
            return (!list.is_empty()).then_some(Self::Sha256(list));
        }
        rule.strip_prefix("publisher:").map(str::trim).filter(|p| !p.is_empty()).map(|p| Self::Publisher(p.to_owned()))
    }

    /// Formats the on-disk `trust` marker written into an installed version directory.
    pub fn marker(&self, sha256: &str) -> String {
        match self {
            Self::Local => "local".to_owned(),
            Self::Sha256(_) => format!("sha256:{sha256}"),
            Self::Publisher(name) => format!("publisher:{name}"),
        }
    }

    /// Whether an on-disk `trust` marker satisfies this build's trust rule.
    pub fn accepts_marker(&self, marker: Option<&str>) -> bool {
        match (marker.map(str::trim), self) {
            (_, Self::Local) => true,
            (None, _) => false,
            (Some(m), Self::Sha256(allowed)) => m.strip_prefix("sha256:").is_some_and(|h| allowed.iter().any(|a| a == h)),
            (Some(m), Self::Publisher(name)) => m.strip_prefix("publisher:") == Some(name.as_str()),
        }
    }

    /// Normalizes `raw_sha256` to lowercase and verifies 64 ASCII hex digits plus trust rules.
    pub fn validate_sha256(&self, raw_sha256: &str) -> Option<String> {
        let sha256 = raw_sha256.to_ascii_lowercase();
        let valid = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        let allowed = !matches!(self, Self::Sha256(list) if !list.contains(&sha256));
        (valid && allowed).then_some(sha256)
    }

    /// Whether `url` is permitted (`local`: loopback/`file:` only; pinned hash/publisher: `https://` or local).
    pub fn allows_url(&self, url: &str) -> bool {
        match self {
            Self::Local => is_local_source(url),
            Self::Sha256(_) | Self::Publisher(_) => url.starts_with("https://") || is_local_source(url),
        }
    }
}

/// Whether `url` is a `file:` URL or plain `http://` targeting loopback.
pub fn is_local_source(url: &str) -> bool {
    if url.starts_with("file:") {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let host = rest.split(['/', '?']).next().unwrap_or_default();
    let host = host.rsplit_once(':').filter(|(h, port)| !h.is_empty() && port.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

/// Resolves a manifest entry `url` against the manifest's own `index` URL.
pub fn resolve_relative_url(index: &str, url: &str) -> String {
    if url.contains("://") || url.starts_with("file:") {
        return url.to_owned();
    }
    if let Some(path) = url.strip_prefix('/') {
        let origin_end = index.find("://").map_or(0, |i| i + 3);
        let origin = index[origin_end..].find('/').map_or(index, |slash| &index[..origin_end + slash]);
        return format!("{origin}/{path}");
    }
    let dir = index.rfind('/').map_or(index, |slash| &index[..=slash]);
    format!("{dir}{url}")
}

/// Extracts the local filesystem path from a `file:` URL, decoding `%XX` sequences.
pub fn local_file_url_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file:")?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let rest = if cfg!(windows) { rest.strip_prefix('/').filter(|r| r.as_bytes().get(1) == Some(&b':')).unwrap_or(rest) } else { rest };
    Some(PathBuf::from(percent_decode(rest)))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(h), Some(l)) = (bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Host (and optional port) component of `url`, used in user-facing fault reports.
pub fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or_default().to_owned()
}

/// True when `path` itself is a symlink or (on Windows) any reparse point such as a junction.
pub fn is_reparse_or_symlink(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        meta.file_attributes() & 0x0400 != 0
    }
    #[cfg(not(windows))]
    false
}

/// HTTP statuses that mean a proxy, filter, or server refused the download.
pub fn blocked_http_status(code: u16) -> bool {
    matches!(code, 401 | 403 | 407 | 451)
}

/// Builds a shared-TLS `ureq::Agent` with external buffers for streaming sidecar archives.
pub fn sidecar_body_agent(timeout: Duration, body_limit: Duration) -> ureq::Agent {
    crate::build_agent(
        crate::with_external_buffers(crate::agent_config())
            .timeout_connect(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .timeout_recv_body(Some(body_limit))
            .build(),
    )
}

/// Builds a shared-TLS `ureq::Agent` for small sidecar release manifests (`body_limit == timeout`).
pub fn sidecar_index_agent(timeout: Duration) -> ureq::Agent {
    sidecar_body_agent(timeout, timeout)
}

/// Why a sidecar host could not be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetReason { NotFound, Refused, TimedOut, Secure, Proxy, Other }

/// Classified HTTP or transport failure from a sidecar request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    Blocked { host: String, status: u16 },
    Server { host: String, status: u16 },
    Unreachable { host: String, why: NetReason },
}

/// Classifies a `ureq::Error` into a blocked status, server error status, or network reason.
pub fn classify_request_error(url: &str, err: ureq::Error) -> RequestError {
    let host = url_host(url);
    let why = match err {
        ureq::Error::StatusCode(status) if blocked_http_status(status) => return RequestError::Blocked { host, status },
        ureq::Error::StatusCode(status) => return RequestError::Server { host, status },
        ureq::Error::Io(e) => return classify_io_error(url, &e),
        ureq::Error::HostNotFound => NetReason::NotFound,
        ureq::Error::ConnectionFailed => NetReason::Refused,
        ureq::Error::Timeout(_) => NetReason::TimedOut,
        ureq::Error::Tls(_) | ureq::Error::Pem(_) | ureq::Error::Rustls(_) | ureq::Error::BadUri(_) => NetReason::Secure,
        ureq::Error::ConnectProxyFailed(_) | ureq::Error::InvalidProxyUrl => NetReason::Proxy,
        _ => NetReason::Other,
    };
    RequestError::Unreachable { host, why }
}

/// Classifies a socket/transport `std::io::Error` into an unreachable `RequestError`.
pub fn classify_io_error(url: &str, err: &std::io::Error) -> RequestError {
    // WSAHOST_NOT_FOUND, WSATRY_AGAIN, WSANO_DATA: the name didn't resolve.
    if cfg!(windows) && matches!(err.raw_os_error(), Some(11001 | 11002 | 11004)) {
        return RequestError::Unreachable { host: url_host(url), why: NetReason::NotFound };
    }
    let why = match err.kind() {
        ErrorKind::ConnectionRefused => NetReason::Refused,
        ErrorKind::TimedOut => NetReason::TimedOut,
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable | ErrorKind::NetworkDown => NetReason::NotFound,
        _ => NetReason::Other,
    };
    RequestError::Unreachable { host: url_host(url), why }
}

/// Failure from [`fetch_small`].
pub enum SmallFetchError { FileNotFound, Request(ureq::Error), Io(std::io::Error) }

/// Reads a small manifest (`<= MAX_INDEX_BYTES`) from a `file:` URL or over HTTP via `make_agent`.
pub fn fetch_small(url: &str, make_agent: impl FnOnce() -> ureq::Agent) -> Result<Vec<u8>, SmallFetchError> {
    let mut body = Vec::new();
    if let Some(path) = local_file_url_path(url) {
        std::fs::File::open(path).and_then(|f| f.take(MAX_INDEX_BYTES).read_to_end(&mut body)).map_err(|_| SmallFetchError::FileNotFound)?;
        return Ok(body);
    }
    let mut resp = make_agent().get(url).call().map_err(SmallFetchError::Request)?;
    resp.body_mut().as_reader().take(MAX_INDEX_BYTES).read_to_end(&mut body).map_err(SmallFetchError::Io)?;
    Ok(body)
}

/// Issues a `GET` for `url`, attaching `Range: bytes={from}-` when `from > 0`.
pub fn get_from(agent: &ureq::Agent, url: &str, from: u64) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    let mut req = agent.get(url);
    if from > 0 {
        req = req.header("Range", format!("bytes={from}-"));
    }
    req.call()
}

/// Parses `<start>` from a `Content-Range: bytes <start>-<end>/<total>` response header.
pub fn content_range_start(resp: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    resp.headers().get("content-range").and_then(|v| v.to_str().ok()).and_then(|r| r.strip_prefix("bytes ")?.split('-').next()?.parse().ok())
}

/// One chunk outcome from [`WatchedReader::next_chunk`].
pub enum ReadChunk { Bytes(Vec<u8>), Eof, Timeout, Error(Option<std::io::Error>) }

/// One slice outcome from [`WatchedReader::read_slice`].
pub enum ReadSlice { Bytes(usize), Silent(Duration), Failed }

/// Reads an HTTP body on a dedicated thread over a bounded 4-slot queue for per-read stall checks.
pub struct WatchedReader {
    chunks: Receiver<std::io::Result<Vec<u8>>>,
    held: Vec<u8>,
    at: usize,
    silent: Duration,
    ended: bool,
}

impl WatchedReader {
    /// Spawns a reader thread named `thread_name`, invoking `on_before_read` before each 64 KiB read.
    pub fn spawn(thread_name: &str, mut reader: Box<dyn Read + Send>, mut on_before_read: impl FnMut() + Send + 'static) -> std::io::Result<Self> {
        let (tx, chunks) = sync_channel(4);
        std::thread::Builder::new().name(thread_name.into()).spawn(move || loop {
            on_before_read();
            let mut chunk = vec![0u8; 64 * 1024];
            match reader.read(&mut chunk) {
                Ok(n) => {
                    chunk.truncate(n);
                    if tx.send(Ok(chunk)).is_err() || n == 0 { break; }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(err) => { tx.send(Err(err)).ok(); break; }
            }
        })?;
        Ok(Self { chunks, held: Vec::new(), at: 0, silent: Duration::ZERO, ended: false })
    }

    /// Waits up to `wait` for the next whole chunk from the reader thread.
    pub fn next_chunk(&mut self, wait: Duration) -> ReadChunk {
        if self.ended {
            return ReadChunk::Eof;
        }
        match self.chunks.recv_timeout(wait) {
            Ok(Ok(chunk)) if chunk.is_empty() => { self.ended = true; self.silent = Duration::ZERO; ReadChunk::Eof }
            Ok(Ok(chunk)) => { self.silent = Duration::ZERO; ReadChunk::Bytes(chunk) }
            Ok(Err(e)) => ReadChunk::Error(Some(e)),
            Err(RecvTimeoutError::Disconnected) => ReadChunk::Error(None),
            Err(RecvTimeoutError::Timeout) => { self.silent += wait; ReadChunk::Timeout }
        }
    }

    /// Fills `buf` from buffered or newly arrived bytes, waiting at most `wait`.
    pub fn read_slice(&mut self, buf: &mut [u8], wait: Duration) -> ReadSlice {
        if self.ended {
            return ReadSlice::Bytes(0);
        }
        if self.at == self.held.len() {
            match self.next_chunk(wait) {
                ReadChunk::Bytes(chunk) => { self.held = chunk; self.at = 0; }
                ReadChunk::Eof => return ReadSlice::Bytes(0),
                ReadChunk::Timeout => return ReadSlice::Silent(self.silent),
                ReadChunk::Error(_) => return ReadSlice::Failed,
            }
        }
        let n = buf.len().min(self.held.len() - self.at);
        buf[..n].copy_from_slice(&self.held[self.at..self.at + n]);
        self.at += n;
        ReadSlice::Bytes(n)
    }
}
