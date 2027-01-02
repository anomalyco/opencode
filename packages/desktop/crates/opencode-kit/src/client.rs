//! The OpenCode server connection: GETs on a worker thread, writes (prompts, replies, stop, new
//! session) on another, `/api/event` on a third, all waking the window when data lands.
//!
//! The password comes from `OPENCODE_SERVER_PASSWORD`, the local OpenCode `service.json`,
//! or a connect link (`Server::with_password`, pairing.rs), and only ever goes into the
//! Authorization header.

#[cfg(not(target_arch = "wasm32"))]
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use rune_core::time::Instant;
use serde_json::Value;

use crate::model::{self, Delivery, Pending, SessionInfo};
use crate::wire_error::{WireError, WireKind};

mod automations;
#[cfg(not(target_arch = "wasm32"))]
pub mod browser_rpc;
mod downloads;
#[cfg(not(target_arch = "wasm32"))]
mod etag_cache;
mod flight;
pub(crate) mod http;
mod hub;
mod ids;
mod jobs;
mod machine_files;
pub mod mcp;
mod media;
mod mentions;
pub use media::MAX_MEDIA_BYTES;
#[cfg(not(target_arch = "wasm32"))]
pub use media::TempMediaFile;
mod output_head;
pub mod p2p;
mod plugins;
#[cfg(not(target_arch = "wasm32"))]
mod polled;
#[cfg(not(target_arch = "wasm32"))]
mod preview;
#[cfg(not(target_arch = "wasm32"))]
pub use preview::{PreviewAbort, PreviewHttpHead};
pub mod rewrite;
mod sse;
#[cfg(not(target_arch = "wasm32"))]
mod sse_reactor;
#[cfg(not(target_arch = "wasm32"))]
mod streams;
mod transcription;
mod upload;
mod voice;
#[cfg(target_arch = "wasm32")]
pub mod web;
mod wire;
mod worker;

pub use automations::{AutomationEndpoint, is_automation_endpoint_unsupported};
pub use downloads::{DownloadError, MAX_DOWNLOAD_BYTES, export_filename, export_filename_with_ext, save_download, save_download_bytes, save_download_text, set_download_dir};
#[cfg(not(target_arch = "wasm32"))] pub use downloads::save_download_file;
pub use hub::{CoalesceOutcome, EventHub, EventReceiver, EventTryIter, HUB_AT, SseStreamFilter, connect_workers, heard_at, heard_at_us, try_coalesce_delta, try_coalesce_stream_event};
pub use ids::{message_id, session_id};
pub use jobs::{JobEndpoint, is_job_endpoint_unsupported};
pub use machine_files::{MachineFileTicket, machine_file_route};
#[cfg(not(target_arch = "wasm32"))]
pub use p2p::{ClientWebSocket, connect_websocket};
pub use p2p::{P2pServerConfig, ServerTransport, parse_p2p_url};
pub use plugins::{PluginEndpoint, is_plugin_endpoint_unsupported};
#[cfg(not(target_arch = "wasm32"))]
pub use streams::verify as verify_streams;

/// In a browser the page's own connection is the stream: nothing to verify.
#[cfg(target_arch = "wasm32")]
pub fn verify_streams() {}
pub use transcription::{
    TranscriptionModel, TranscriptionRequest, TranscriptionResult, encode_wav_pcm16_mono,
    parse_transcription_models, parse_transcription_result,
};
pub use upload::UploadError;
pub use voice::{
    VoiceModelInfo, VoiceModels, VoiceSessionRequest, VoiceTransport, VoiceTransportInput,
    VoiceTransportType, parse_voice_models, parse_voice_transport, voice_video_frame_event,
};
pub use wire::{DeltaKind, EventLocation, FlagsOutcome, Incoming, PartLifecycleKind, PreparedToolEvent, Request, StreamDelta, StreamPartLifecycle, StreamStep, StreamUsageUpdated, Ticket, TicketKind, ToolEventKind, Write};
pub use worker::{SESSION_INDEX_LIMIT, SESSION_INDEX_PATH, connect, connect_with_idle};
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use worker::{install_rewind_write_hook, install_session_menu_write_hook};

pub const DEFAULT_SERVER: &str = "http://127.0.0.1:4096";

/// The server to use when no `--server` was passed: `OPENCODE_SERVER_URL` when set (a Mac that
/// reaches another Mac's server through a tunnel sets it with `launchctl setenv`, so opening the
/// app from Spotlight or a launcher still finds it), else [`DEFAULT_SERVER`].
pub fn default_server() -> String {
    // Public standalone client API; opencode-kit has no app config.rs layer.
    #[allow(clippy::disallowed_methods)]
    server_or_default(std::env::var("OPENCODE_SERVER_URL").ok())
}

fn server_or_default(env: Option<String>) -> String {
    env.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()).unwrap_or_else(|| DEFAULT_SERVER.to_owned())
}

/// Sent as `X-OpenCode-Capabilities` on message and inbox reads by a [`Server`] built with
/// [`Server::with_media_refs`]: the server may answer with `media:<hash>` refs (see
/// [`model::Attachment`]) instead of inline bytes. Servers without it ignore the header.
pub const MEDIA_CAPABILITY: &str = "experimental-media-uri";

pub use crate::prompt::{AgentInput, FileInput, Inline, Mention, PathAttachment, Prompt, SkillInput};

/// `encodeURIComponent`, for a query value.
pub(crate) fn encode_component(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Splits `base` at `#` and `?` after trimming surrounding whitespace.
pub(crate) fn split_base_query(base: &str) -> (&str, &str) {
    let without_frag = base.trim().split('#').next().unwrap_or("");
    without_frag.split_once('?').unwrap_or((without_frag, ""))
}

/// Splits `base` at `#` and `?`, returning a lowercase `ws://` or `wss://` prefix without
/// trailing slashes and any existing query string. Scheme-less inputs default to `ws://`; any
/// other scheme returns `Err(scheme)`.
pub(crate) fn ws_base_and_query(base: &str) -> Result<(String, &str), &str> {
    let (raw_base, existing_query) = split_base_query(base);
    let ws_base = match raw_base.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("wss") => {
            format!("wss://{}", rest.trim_end_matches('/'))
        }
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("ws") => {
            format!("ws://{}", rest.trim_end_matches('/'))
        }
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("p2p") => {
            let h = rest.trim_end_matches('/');
            if h.ends_with(".p2p") { format!("ws://{h}") } else { format!("ws://{h}.p2p") }
        }
        Some((scheme, _)) => return Err(scheme),
        None => format!("ws://{}", raw_base.trim_end_matches('/')),
    };
    Ok((ws_base, existing_query))
}

/// Resolves an `http(s)` or `ws(s)` URL's authority to deduplicated socket addresses, ordered
/// IPv4-first with dual-stack loopback for exact `localhost` (without rewriting `*.localhost`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn resolve_url_addrs(url: &str) -> Vec<SocketAddr> {
    let Some((scheme, rest)) = url.trim().split_once("://") else { return Vec::new() };
    let default_port = if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("wss") {
        443
    } else if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("ws") {
        80
    } else {
        return Vec::new();
    };
    let Some(raw_auth) = rest.split(['/', '?', '#']).next() else { return Vec::new() };
    let authority = raw_auth.rsplit_once('@').map_or(raw_auth, |(_, h)| h);
    if authority.is_empty() {
        return Vec::new();
    }
    let parse_port = |p: &str| -> Option<u16> {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        p.parse::<u16>().ok()
    };
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((h, after_close)) = after_open.split_once(']') else { return Vec::new() };
        let Ok(v6) = h.parse::<Ipv6Addr>() else { return Vec::new() };
        let port = if let Some(p) = after_close.strip_prefix(':') {
            let Some(port) = parse_port(p) else { return Vec::new() };
            port
        } else if after_close.is_empty() {
            default_port
        } else {
            return Vec::new();
        };
        return vec![SocketAddr::new(IpAddr::V6(v6), port)];
    }
    let (host, port) = if let Some((h, p)) = authority.rsplit_once(':') {
        let Some(port) = parse_port(p) else { return Vec::new() };
        if h.contains(':') {
            return Vec::new();
        }
        (h, port)
    } else {
        (authority, default_port)
    };
    if host.is_empty() {
        return Vec::new();
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return vec![SocketAddr::new(ip, port)];
    }
    if host.eq_ignore_ascii_case("localhost") {
        return vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ];
    }
    let mut out = Vec::new();
    if let Ok(iter) = (host, port).to_socket_addrs() {
        for addr in iter {
            if !out.contains(&addr) {
                out.push(addr);
            }
        }
    }
    out.sort_by_key(|a| u8::from(a.is_ipv6()));
    out
}

/// Connects to the first reachable address in `addrs` within `deadline`, splitting remaining time
/// across attempts while giving each non-final attempt at least `min_slice` when time permits.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn connect_first_tcp(addrs: &[SocketAddr], deadline: Instant, min_slice: Duration) -> Option<TcpStream> {
    for (idx, addr) in addrs.iter().enumerate() {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        let left = (addrs.len() - idx).min(u32::MAX as usize) as u32;
        let slice = if left > 1 { (rem / left).max(min_slice).min(rem) } else { rem };
        if let Ok(tcp) = TcpStream::connect_timeout(addr, slice) {
            return Some(tcp);
        }
    }
    None
}

/// `data:<mime>;base64,<bytes>`.
pub fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", base64(bytes))
}

fn list(v: &Value) -> Vec<Value> {
    v["data"].as_array().or_else(|| v.as_array()).cloned().unwrap_or_default()
}

/// When a read's response started (headers in), its body's size, and when JSON parsing began.
#[derive(Clone, Copy, Debug)]
pub struct ReadTiming {
    pub first_byte: Instant,
    pub bytes: usize,
    pub parsing: Instant,
}

/// What a prompt's or command's POST must get back to count as taken ([`Server::write_bytes`]).
#[derive(Clone, Copy)]
pub(crate) enum Expect<'a> {
    /// A 2xx JSON `{ data: { id } }`, the id the prompt carried when it carried one.
    Prompt(Option<&'a str>),
    /// A `204`, or a 2xx JSON.
    Command,
}

/// How long a prompt's admission may take before its reply counts as lost. A plain prompt gets
/// 15 s. Inline images ride in the body as `data:` URLs, and the server decodes and resizes each
/// one before it answers, so a body of several MB gets a second more for every 256 KiB: enough
/// for a slow link to a remote server and a slow machine's resizing. A fixed 15 s cut such a
/// prompt off every time, the server dropped the half-admitted request, and the outbox sent
/// the whole body again, forever.
pub(crate) fn admission_timeout(body_bytes: usize) -> Duration {
    const BASE: Duration = Duration::from_secs(15);
    const BYTES_PER_SECOND: u64 = 256 << 10;
    BASE + Duration::from_secs(body_bytes as u64 / BYTES_PER_SECOND)
}

/// A prompt's request, made before it's sent ([`Server::prepare`]).
pub enum Prepared {
    Prompt(Vec<u8>),
    Command(Vec<u8>),
}

#[derive(Clone)]
pub struct Server {
    /// Server origin URL without trailing slash; expected immutable after construction (mutating
    /// it bypasses the shared cached agent in [`Server::agent`]).
    pub base: String,
    pub(crate) auth: Option<String>,
    pub(crate) media_refs: bool,
    /// Its files aren't this machine's even on a loopback address (a WSL distro's server, an SSH
    /// tunnel), as Desktop treats a contributed server.
    pub(crate) remote_files: bool,
    /// Optional server scope key (`ServerKey`) for per-server project/worktree/VCS metadata
    /// isolation across worker threads.
    pub(crate) scope: Option<std::sync::Arc<str>>,
    /// Every request's connections, kept alive between them ([`http::agent_for`]), made on the
    /// first request ([`Server::agent`]) and shared across clones with the same `base` and `auth`.
    /// Records the `base` it was initialized for so mutating `pub base` never reuses a mismatched
    /// agent (e.g. plain-`http://` or loopback proxy bypass).
    pub(crate) agent: std::sync::Arc<std::sync::OnceLock<(String, ureq::Agent)>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) transport: std::sync::Arc<flight::TransportState>,
    pub(crate) p2p: Option<std::sync::Arc<P2pServerConfig>>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server").field("base", &crate::servers::redact_url_userinfo(&self.base)).finish_non_exhaustive()
    }
}

fn base64(input: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(input)
}

/// Appends `input`'s standard base64 to `out`, encoded in place.
pub(crate) fn base64_into(input: &[u8], out: &mut Vec<u8>) {
    use base64::Engine;
    let start = out.len();
    out.resize(start + input.len().div_ceil(3) * 4, 0);
    let written = base64::engine::general_purpose::STANDARD.encode_slice(input, &mut out[start..]).unwrap_or(0);
    out.truncate(start + written);
}

impl Server {
    /// Interrupt only sleeping stream retries; healthy streams stay connected.
    pub fn wake_reconnects() { worker::wake_reconnects(); }
    pub fn new(base: &str) -> Server {
        let clean = base.trim_end_matches('/').to_owned();
        // Public standalone client API; opencode-kit has no app config.rs layer.
        #[allow(clippy::disallowed_methods)]
        let password = std::env::var("OPENCODE_SERVER_PASSWORD")
            .ok()
            .or_else(|| crate::local_service::password_for_base(&clean));
        let auth = password
            .filter(|p| !p.is_empty())
            .map(|p| format!("Basic {}", base64(format!("opencode:{p}").as_bytes())));
        Server { agent: std::sync::Arc::new(std::sync::OnceLock::new()), transport: std::sync::Arc::default(), base: clean, auth, media_refs: false, remote_files: false, scope: None, p2p: None }
    }

    /// `base` with no password (not even the environment's), for a caller that brings its own.
    pub fn anonymous(base: &str) -> Server {
        let clean = base.trim_end_matches('/').to_owned();
        Server { agent: std::sync::Arc::new(std::sync::OnceLock::new()), transport: std::sync::Arc::default(), base: clean, auth: None, media_refs: false, remote_files: false, scope: None, p2p: None }
    }

    /// Joins `self.base` (without surrounding whitespace, `#fragment`, or trailing `/`) with
    /// `path`, preserving any query string carried on `self.base`.
    pub(crate) fn endpoint_url(&self, path: &str) -> String {
        if let Some(cfg) = &self.p2p { return format!("http://{}{path}", cfg.virtual_host()); }
        let base = self.base.trim();
        let (raw_base, base_query) = if base.contains(['?', '#']) { split_base_query(base) } else { (base, "") };
        let clean_base = raw_base.trim_end_matches('/');
        if base_query.is_empty() {
            return format!("{clean_base}{path}");
        }
        match path.split_once('?') {
            Some((route, q)) if !q.is_empty() => format!("{clean_base}{route}?{base_query}&{q}"),
            Some((route, _)) => format!("{clean_base}{route}?{base_query}"),
            None => format!("{clean_base}{path}?{base_query}"),
        }
    }

    /// Binds this connection to server scope `scope` (typically `ServerKey::as_str()`) so
    /// off-thread project/worktree/VCS metadata stays isolated per server.
    pub fn with_scope(mut self, scope: impl AsRef<str>) -> Server {
        let s = scope.as_ref();
        self.scope = (!s.is_empty()).then(|| std::sync::Arc::from(s));
        self
    }

    /// Server scope key for per-server project/worktree/VCS metadata isolation.
    pub fn project_scope(&self) -> &str {
        self.scope.as_deref().unwrap_or(crate::servers::ServerKey::SIDECAR)
    }

    /// Uses HTTP Basic credentials (`username`, defaulting to `"opencode"` when absent or empty,
    /// and `password`) in place of any credentials `new` found.
    pub fn with_basic_auth(mut self, username: Option<&str>, password: &str) -> Server {
        if self.p2p.is_some() { return self; }
        let user = username.map(str::trim).filter(|u| !u.is_empty()).unwrap_or("opencode");
        let next = (!password.is_empty()).then(|| format!("Basic {}", base64(format!("{user}:{password}").as_bytes())));
        if self.auth != next {
            self.auth = next;
            self.agent = std::sync::Arc::new(std::sync::OnceLock::new());
            self.transport = std::sync::Arc::default();
        }
        self
    }

    /// Uses `password` (a token from a connect link, say) in place of the one `new` found.
    pub fn with_password(self, password: &str) -> Server {
        self.with_basic_auth(None, password)
    }

    /// The `Authorization` header value this connection sends, if any.
    pub fn auth_header(&self) -> Option<&str> {
        self.auth.as_deref()
    }

    /// Marks its files as another machine's though it answers on a loopback address.
    pub fn with_remote_files(mut self) -> Server {
        self.remote_files = true;
        self
    }

    /// Opts `connect`'s message and inbox reads into `media:` refs ([`MEDIA_CAPABILITY`]). Off by
    /// default. A media-capable client can fetch refs with `Server::media`, but should not
    /// enable this on a connection shared by background tasks: some servers initialize the
    /// session's location to resolve its media configuration, recording project activity.
    pub fn with_media_refs(mut self) -> Server {
        self.media_refs = true;
        self
    }

    /// A read `connect` makes: with the capability header when opted in.
    pub async fn read(&self, path: &str) -> Result<Value, WireError> {
        self.get_with(path, self.media_refs.then_some(MEDIA_CAPABILITY)).await
    }

    /// A quick TCP check, so a missing server falls back to the fixture without waiting.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn reachable(&self) -> bool {
        if self.p2p.is_some() { return opencode_p2p::is_library_available(); }
        let addrs = resolve_url_addrs(&self.base);
        if addrs.is_empty() {
            return false;
        }
        let deadline = Instant::now() + Duration::from_millis(250);
        connect_first_tcp(&addrs, deadline, Duration::from_millis(75)).is_some()
    }

    /// The server shares this machine's filesystem, so a local path means the same file there.
    pub fn is_local(&self) -> bool {
        !self.remote_files && crate::servers::loopback_origin(&self.base).is_some()
    }

    pub async fn get(&self, path: &str) -> Result<Value, WireError> {
        self.get_with(path, None).await
    }

    /// `get`, waiting out a server that answers 503 while it starts: `GET /api/skill` waits for
    /// the server's plugins and refuses with `ServiceUnavailableError` until they've loaded. It
    /// tries again after 0.25, 0.5, 1, 2 and 4 s, so off the app's thread only.
    pub async fn get_ready(&self, path: &str) -> Result<Value, WireError> {
        #[cfg(not(target_arch = "wasm32"))] let answer = self.get_ready_answer_sync(path, Duration::from_secs(15))?;
        #[cfg(target_arch = "wasm32")] let answer = self.get_ready_answer_boxed(path, Duration::from_secs(15)).await?;
        answer.json("GET", path).map(|(v, _, _)| v)
    }

    /// `f`, again while it's refused with 503.
    pub(crate) async fn ready<T, F, Fut>(&self, mut f: F) -> Result<T, WireError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, WireError>>,
    {
        let mut wait = Duration::from_millis(250);
        for _ in 0..5 {
            match f().await {
                Err(e) if e.status() == Some(503) => crate::async_task::sleep_async(wait).await,
                done => return done,
            }
            wait *= 2;
        }
        f().await
    }

    async fn get_with(&self, path: &str, capabilities: Option<&str>) -> Result<Value, WireError> {
        self.get_json(path, capabilities, Duration::from_secs(15)).await.map(|(v, _)| v)
    }

    /// `GET path`'s unparsed JSON (its keys in the server's order), waiting out a server that
    /// answers 503 while it starts, as [`Self::get_ready`] does: off the app's thread only.
    pub async fn get_text_ready(&self, path: &str) -> Result<String, WireError> {
        #[cfg(not(target_arch = "wasm32"))] let answer = self.get_ready_answer_sync(path, Duration::from_secs(15))?;
        #[cfg(target_arch = "wasm32")] let answer = self.get_ready_answer_boxed(path, Duration::from_secs(15)).await?;
        // Checked as JSON for whom it came from; handed back as the text it was.
        let text = String::from_utf8_lossy(&answer.body).into_owned();
        answer.json("GET", path).map(|_| text)
    }

    /// A GET of OpenCode's JSON within `timeout`.
    pub(crate) async fn get_json(&self, path: &str, capabilities: Option<&str>, timeout: Duration) -> Result<(Value, ReadTiming), WireError> {
        #[cfg(not(target_arch = "wasm32"))] { self.get_json_sync(path, capabilities, timeout) }
        #[cfg(target_arch = "wasm32")] { self.get_json_boxed(path, capabilities, timeout).await }
    }

    /// The bytes behind a `media:<hash>` ref (`GET /api/experimental/media/:hash`). They never
    /// change, so callers cache them by hash; a 404 means nothing references them anymore.
    pub async fn media(&self, hash: &str) -> Result<Vec<u8>, WireError> {
        self.get_bytes(&format!("/api/experimental/media/{hash}")).await
    }

    /// Raw bytes from `path` (such as `/api/fs/read/<path>?location[directory]=…`).
    pub async fn get_bytes(&self, path: &str) -> Result<Vec<u8>, WireError> {
        #[cfg(not(target_arch = "wasm32"))] { self.get_bytes_sync(path, Duration::from_secs(60), None) }
        #[cfg(target_arch = "wasm32")] { self.get_bytes_boxed(path, Duration::from_secs(60), None).await }
    }

    /// A write: `method` with an optional JSON body; OpenCode's empty (204) reply is `Value::Null`.
    pub async fn write(&self, method: &'static str, path: &str, body: Option<Value>) -> Result<Value, WireError> {
        self.write_within(method, path, body, Duration::from_secs(15)).await
    }

    /// A prompt's or command's POST (`body` already made, `Prompt::body_bytes`), taken only on an
    /// answer that proves OpenCode took it: OpenCode's JSON (`http::Answer::json`) of the shape
    /// `expect` names. Anything else is an error, so the prompt's outbox row stays.
    pub(crate) async fn write_bytes(&self, path: &str, body: Vec<u8>, expect: Expect<'_>) -> Result<Value, WireError> { self.write_bytes_boxed(path, body, expect).await }
    #[inline(never)] fn write_bytes_boxed<'a>(&'a self, path: &'a str, body: Vec<u8>, expect: Expect<'a>) -> crate::async_task::BoxFuture<'a, Result<Value, WireError>> { Box::pin(async move {
        rune_core::marks::mark("net.sending");
        // `POST /api/session/:id/command` runs until completion (`packages/app/src/composer/submit.ts`);
        // only prompt admission carries a cap.
        let timeout = matches!(expect, Expect::Prompt(_)).then(|| admission_timeout(body.len()));
        let answer = self.exchange("POST", path, Some(&body), timeout, &[]).await?;
        let status = answer.status;
        let (v, _, _) = answer.json("POST", path)?;
        let what = match (expect, v["data"]["id"].as_str()) {
            (Expect::Command, _) => return Ok(v),
            (Expect::Prompt(Some(want)), Some(got)) if got != want => format!("JSON naming message {got}, not {want}"),
            (Expect::Prompt(_), Some(_)) => return Ok(v),
            (Expect::Prompt(_), None) => "JSON without the message's id (data.id)".into(),
        };
        Err(crate::wire_error::WireError::new("POST", path, crate::wire_error::WireKind::NotOpenCode { status, what }))
    }) }

    /// `write`, waiting up to `timeout` for the reply.
    pub(crate) async fn write_within(&self, method: &'static str, path: &str, body: Option<Value>, timeout: Duration) -> Result<Value, WireError> {
        #[cfg(not(target_arch = "wasm32"))] { self.write_json_sync(method, path, body, timeout) }
        #[cfg(target_arch = "wasm32")] { self.write_json_boxed(method, path, body, timeout).await }
    }

    /// A write that counts only when OpenCode answers it: never a redirect followed to a sign-in
    /// page, never a 200 that isn't OpenCode's JSON (`http::Answer::json`).
    pub(crate) async fn write_raw(&self, method: &'static str, path: &str, body: Option<Vec<u8>>, timeout: Option<Duration>) -> Result<Value, WireError> {
        #[cfg(not(target_arch = "wasm32"))] { self.write_raw_sync(method, path, body.as_deref(), timeout) }
        #[cfg(target_arch = "wasm32")] { self.write_raw_boxed(method, path, body, timeout).await }
    }

    /// `POST /session/:id/prompt`. Tests point this at a local mock, never the live server.
    pub async fn send_prompt(&self, session: &str, text: &str) -> Result<(), WireError> {
        self.write("POST", &format!("/api/session/{session}/prompt"), Some(serde_json::json!({ "text": text }))).await.map(|_| ())
    }

    /// `POST /session/:id/prompt` with an id and files; returns the id the server gave the
    /// message (`data.id`), which is `prompt.id` when that was set.
    pub async fn send(&self, session: &str, prompt: &Prompt) -> Result<Option<String>, WireError> {
        let request = self.prepare(session, prompt).await;
        self.send_prepared(session, prompt, request).await
    }

    /// What [`Server::send`] posts, made before anything is sent: a command's body, or the
    /// prompt's with the files its comments mention (reads only, no change on the server).
    pub async fn prepare(&self, session: &str, prompt: &Prompt) -> Prepared {
        rune_core::marks::mark("net.prompt");
        let request = match prompt.command {
            Some(_) => Prepared::Command(prompt.command_body().to_string().into_bytes()),
            None => Prepared::Prompt(self.with_mentions(None, session, prompt).await.body_bytes()),
        };
        rune_core::marks::mark("net.body");
        request
    }

    /// Sends what [`Server::prepare`] made: the agent and model switches, then the prompt.
    pub async fn send_prepared(&self, session: &str, prompt: &Prompt, request: Prepared) -> Result<Option<String>, WireError> {
        self.apply_choice(session, prompt).await?;
        self.post_prepared(session, prompt, request).await
    }

    /// Posts the already-prepared command or prompt body after [`Self::apply_choice`].
    pub(crate) async fn post_prepared(&self, session: &str, prompt: &Prompt, request: Prepared) -> Result<Option<String>, WireError> {
        match request {
            Prepared::Command(body) => self.write_bytes(&format!("/api/session/{session}/command"), body, Expect::Command).await.map(|_| None),
            Prepared::Prompt(body) => {
                let v = self.write_bytes(&format!("/api/session/{session}/prompt"), body, Expect::Prompt(prompt.id.as_deref())).await?;
                rune_core::marks::mark("net.answered");
                Ok(v["data"]["id"].as_str().map(str::to_owned))
            }
        }
    }

    /// Desktop's `applySelection`: a prompt that runs now (a steer, or any prompt to an idle
    /// session) switches the session's agent, then its model, before it's admitted. A queued one
    /// mustn't reconfigure the turn it waits behind, so it only records its choice.
    pub(crate) async fn apply_choice(&self, session: &str, prompt: &Prompt) -> Result<(), WireError> {
        if prompt.delivery == Some(Delivery::Queue) {
            return Ok(());
        }
        if let Some(agent) = &prompt.agent {
            self.switch_agent(session, agent).await?;
        }
        if let Some(m) = &prompt.model {
            self.switch_model(session, m).await?;
        }
        Ok(())
    }

    /// `session.switchAgent`: `{"agent": …}`.
    pub async fn switch_agent(&self, session: &str, agent: &str) -> Result<(), WireError> {
        self.write("POST", &format!("/api/session/{session}/agent"), Some(serde_json::json!({ "agent": agent }))).await.map(|_| ())
    }

    /// `session.switchModel`: `{"model": {id, providerID, variant?}}`, no variant for the model's
    /// default.
    pub async fn switch_model(&self, session: &str, m: &model::ModelRef) -> Result<(), WireError> {
        let mut v = serde_json::json!({ "id": m.id, "providerID": m.provider });
        if !m.variant.is_empty() && m.variant != "default" {
            v["variant"] = m.variant.clone().into();
        }
        self.write("POST", &format!("/api/session/{session}/model"), Some(serde_json::json!({ "model": v }))).await.map(|_| ())
    }

    /// `decision`: `once`, `always` or `reject`. Set `auto` when replying from client auto-accept.
    pub async fn reply_permission(&self, session: &str, request: &str, decision: &str, auto: bool) -> Result<(), WireError> {
        let path = format!("/api/session/{session}/permission/{request}/reply");
        let mut body = serde_json::json!({ "decision": decision });
        if auto {
            body["reason"] = "auto".into();
        }
        self.write("POST", &path, Some(body)).await.map(|_| ())
    }

    /// Stops the session's current run.
    pub async fn interrupt(&self, session: &str) -> Result<(), WireError> {
        self.write("POST", &format!("/api/session/{session}/interrupt"), None).await.map(|_| ())
    }

    /// Stop, as Desktop's composer asks it (`session/composer/adapter.ts:56-60`): `interrupt`
    /// with `resume=true`, so the server goes on with the steers already waiting (and manual
    /// compactions and moves) while queued prompts stay parked.
    pub async fn stop(&self, session: &str) -> Result<Option<bool>, WireError> {
        self.write("POST", &format!("/api/session/{session}/interrupt?resume=true"), None).await.map(|v| v["interrupted"].as_bool())
    }

    /// `session.background`: moves the session's running shells and subagents that block its run
    /// to the background, so the run goes on to its next step. The server moves each job once
    /// and ignores the call when nothing blocks.
    pub async fn background(&self, session: &str) -> Result<(), WireError> {
        self.write("POST", &format!("/api/session/{session}/background"), None).await.map(|_| ())
    }

    pub async fn create_session(&self, directory: &str) -> Result<SessionInfo, WireError> {
        self.create(serde_json::json!({ "location": { "directory": directory } })).await
    }

    /// `create_session` under `id`, running `agent` and `model` from the start (Desktop's
    /// `session.create` from the new-session page), so its first prompt needs no switches.
    pub async fn create_session_as(&self, id: &str, directory: &str, agent: Option<&str>, model: Option<&model::ModelRef>) -> Result<SessionInfo, WireError> {
        let mut body = serde_json::json!({ "id": id, "location": { "directory": directory } });
        if let Some(agent) = agent {
            body["agent"] = agent.into();
        }
        if let Some(m) = model {
            body["model"] = serde_json::json!({ "id": m.id, "providerID": m.provider });
            if !m.variant.is_empty() && m.variant != "default" {
                body["model"]["variant"] = m.variant.clone().into();
            }
        }
        self.create(body).await
    }

    async fn create(&self, body: Value) -> Result<SessionInfo, WireError> {
        let v = self.write("POST", "/api/session", Some(body)).await?;
        let info = model::parse_session(v.get("data").unwrap_or(&v));
        if info.id.is_empty() { Err(WireError::new("POST", "/api/session", WireKind::Shape("no session in the reply".into()))) } else { Ok(info) }
    }

    /// Create and admit the first prompt, calling `after_create` between `POST /api/session` and
    /// `POST /prompt` (used by the fail-open `<= 1 s` new-session browser-attach gate).
    pub async fn start_as(&self, id: &str, directory: &str, prompt: &Prompt, after_create: impl FnOnce(&SessionInfo)) -> Result<SessionInfo, WireError> {
        let info = self.create_session_as(id, directory, prompt.agent.as_deref(), prompt.model.as_ref()).await?;
        // The create already chose the agent and model, so no switches before the prompt.
        after_create(&info);
        self.admit_first_prompt_boxed(id, directory, prompt).await.map(|()| info)
    }
    #[inline(never)] fn admit_first_prompt_boxed<'a>(&'a self, id: &'a str, directory: &'a str, prompt: &'a Prompt) -> crate::async_task::BoxFuture<'a, Result<(), WireError>> { Box::pin(async move {
        let prompt = self.with_mentions(Some(directory), id, prompt).await;
        match self.write_bytes(&format!("/api/session/{id}/prompt"), prompt.body_bytes(), Expect::Prompt(prompt.id.as_deref())).await {
            Ok(_) => Ok(()),
            Err(e) => {
                // A lost reply may be the only missing part of a successful first turn.
                // Deleting the session then destroys both the message and its receipt.
                if e.is_skill_load_error() || matches!(e.kind, WireKind::Status { status, .. } if (400..500).contains(&status) && ![408, 409, 425, 429].contains(&status)) {
                    self.delete_session(id).await.ok();
                }
                Err(e)
            }
        }
    }) }

    /// `worktree.create`: a new worktree of `project` from the checkout `from`, on `branch` or
    /// the checkout's current one; returns its directory. The server runs the project's setup
    /// script before it answers (often a dependency install), so this waits up to ten minutes.
    pub async fn create_worktree(&self, project: &str, from: &str, branch: Option<&str>) -> Result<String, WireError> {
        let mut body = serde_json::json!({ "projectID": project, "from": from });
        if let Some(b) = branch {
            body["branch"] = b.into();
        }
        let v = self.write_within("POST", "/api/worktree", Some(body), Duration::from_secs(600)).await?;
        v.get("data").unwrap_or(&v)["directory"].as_str().map(str::to_owned).ok_or_else(|| WireError::new("POST", "/api/worktree", WireKind::Shape("no directory in the reply".into())))
    }

    /// `worktree.remove`, forced: deletes the worktree `directory` of `project` and every file in
    /// it, waiting up to two minutes (Desktop's `WORKSPACE_REMOVE_TIMEOUT_MS`).
    pub async fn remove_worktree(&self, project: &str, directory: &str) -> Result<(), WireError> {
        self.remove_worktree_force(project, directory, true).await
    }

    /// `StartInNewWorktree`: the worktree, then `start_as` in it.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_in_new_worktree(&self, id: &str, project: &str, from: &str, branch: Option<&str>, prompt: &Prompt, made: impl FnOnce(), after_create: impl FnOnce(&SessionInfo)) -> Result<SessionInfo, WireError> {
        let directory = self.create_worktree(project, from, branch).await?;
        made();
        self.start_as(id, &directory, prompt, after_create).await
    }

    /// `vcs.branch.list`: up to 50 branches at `directory` whose names hold `search`.
    pub async fn branches(&self, directory: &str, search: &str) -> Result<Vec<String>, WireError> {
        let path = format!("/api/vcs/branch?location%5Bdirectory%5D={}&search={}&limit=50", encode_component(directory), encode_component(search));
        self.get_json_with(&path, crate::project::parse_branches_bytes).await
    }

    /// Resolves `directory` (`GET /api/location?location[directory]=…`), registering its project
    /// on the server as Desktop's `projects.add` does.
    pub async fn resolve_location(&self, directory: &str) -> Result<model::LocationInfo, WireError> {
        let path = format!("/api/location?location%5Bdirectory%5D={}", encode_component(directory));
        self.get_json_with(&path, crate::project::parse_location_bytes).await?
            .ok_or_else(|| WireError::new("GET", &path, WireKind::Shape("no location in the reply".into())))
    }

    /// Lists the server's non-archived projects (`GET /api/project`).
    pub async fn projects(&self) -> Result<Vec<model::Project>, WireError> {
        let scope = self.project_scope();
        let raw = self.get_json_with("/api/project", crate::project::parse_projects_wire_bytes).await?;
        Ok(crate::project::with_project_scope(scope, || crate::project::commit_projects(raw)))
    }

    /// Running session IDs (`GET /api/session/active`), streamed directly from UTF-8 JSON bytes.
    pub(crate) async fn active_sessions(&self) -> Result<Vec<String>, WireError> {
        self.get_json_with("/api/session/active", crate::project::parse_active_session_ids_bytes).await
    }

    /// All worktree directories and OpenCode-managed worktree directories for `project`,
    /// excluding `root`, decoded in one zero-DOM pass from `GET /api/worktree?projectID=…`.
    pub(crate) async fn worktrees(&self, project: &str, root: &str) -> Result<(Vec<String>, Vec<String>), WireError> {
        let path = format!("/api/worktree?projectID={}", encode_component(project));
        self.get_json_with(&path, |bytes| crate::project::parse_worktrees_pair_bytes(bytes, root)).await
    }

    /// Every direct subagent session of `session`, newest first, in pages of 200 (Desktop's
    /// `listChildren`).
    pub async fn children(&self, session: &str) -> Result<Vec<model::SessionInfo>, WireError> {
        self.fetch_children(session).await
    }

    /// Registers `directory` as a project on the server and returns its resolved location and the
    /// refreshed project list.
    pub async fn open_project(&self, directory: &str) -> Result<(model::LocationInfo, Vec<model::Project>), WireError> {
        let location = self.resolve_location(directory).await?;
        let projects = self.projects().await?;
        Ok((location, projects))
    }

    pub async fn delete_session(&self, session: &str) -> Result<(), WireError> {
        self.write("DELETE", &format!("/api/session/{session}"), None).await.map(|_| ())
    }

    pub async fn cancel_inbox(&self, session: &str, item: &str) -> Result<(), WireError> {
        self.write("DELETE", &format!("/api/session/{session}/inbox/{item}"), None).await.map(|_| ())
    }

    pub async fn set_delivery(&self, session: &str, item: &str, delivery: Delivery) -> Result<(), WireError> {
        let body = serde_json::json!({ "delivery": delivery.as_str() });
        self.write("PATCH", &format!("/api/session/{session}/inbox/{item}"), Some(body)).await.map(|_| ())
    }

    /// Open permission requests for `session`, propagating errors so callers never prune on failure.
    pub async fn pending_permissions(&self, session: &str) -> Result<Vec<Pending>, WireError> {
        self.get_json_with(&format!("/api/session/{session}/permission"), Pending::parse_permissions_bytes).await
    }

    /// Open structured forms for `session`, propagating errors so callers never prune on failure.
    pub async fn pending_forms(&self, session: &str) -> Result<Vec<Pending>, WireError> {
        self.get_json_with(&format!("/api/session/{session}/form"), Pending::parse_forms_bytes).await
    }

    /// The session's open permission requests and forms.
    pub async fn pending(&self, session: &str) -> Vec<Pending> {
        let mut out = self.pending_permissions(session).await.unwrap_or_default();
        out.extend(self.pending_forms(session).await.unwrap_or_default());
        out
    }
}

/// Non-blocking approximate heap bytes retained by the native shared SSE reactor's active stream
/// framing buffers and pending attach queue (`0` on `wasm32`).
pub fn sse_reactor_estimated_bytes() -> usize {
    #[cfg(not(target_arch = "wasm32"))]
    {
        sse_reactor::estimated_bytes()
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}
