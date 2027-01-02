//! Direct `blood-p2p` (`opencode-http/1`) transport integration for [`Server`](super::Server).
//!
//! Zero local proxy ports: REST requests plug [`opencode_p2p::P2pStream`] into a custom `ureq`
//! `Connector` / `Transport`, SSE plugs it into the shared `opencode-events-rune` reactor, and
//! WebSockets run `tungstenite`'s HTTP Upgrade directly over `P2pStream`.

use std::fmt;

/// Remote server identity and client seed for a direct `blood-p2p` (`opencode-http/1`) server.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct P2pServerConfig {
    /// Hashed v2 32-byte `peer_id` of the remote OpenCode server (from `p2p://<64-hex>`).
    pub server_pub: [u8; 32],
    /// Signaling / relay WebSocket URLs (defaults to `wss://p2p.anoma.ly/ws` when empty).
    pub relays: Vec<String>,
    /// This Desktop installation's 32-byte Ed25519 private seed.
    pub client_seed: [u8; 32],
}

impl fmt::Debug for P2pServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("P2pServerConfig")
            .field("server_pub", &self.server_pub_hex())
            .field("relays", &self.relays)
            .field("client_seed", &"[REDACTED]")
            .finish()
    }
}

impl P2pServerConfig {
    pub fn new(server_pub: [u8; 32], relays: Vec<String>, client_seed: [u8; 32]) -> Self {
        Self { server_pub, relays, client_seed }
    }

    /// Lowercase 64-character hex encoding of `server_pub`.
    pub fn server_pub_hex(&self) -> String {
        encode_hex_32(&self.server_pub)
    }

    /// Canonical `p2p://<server_pub_hex>` base URL identifying this server.
    pub fn base_url(&self) -> String {
        format!("p2p://{}", self.server_pub_hex())
    }

    /// Virtual HTTP `Host` header authority (`<server_pub_hex>.p2p`) used inside `opencode-http/1`.
    pub fn virtual_host(&self) -> String {
        format!("{}.p2p", self.server_pub_hex())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn to_target(&self) -> opencode_p2p::P2pTarget {
        opencode_p2p::P2pTarget::new(self.server_pub, self.relays.clone(), self.client_seed)
    }
}

/// Transport mode of a [`Server`](super::Server).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerTransport {
    Http,
    P2p(P2pServerConfig),
}

/// Parses a `p2p://<64-hex-chars>` URL (ignoring any trailing slash, path, query, or fragment)
/// into its 32-byte hashed v2 `peer_id`.
pub fn parse_p2p_url(url: &str) -> Option<[u8; 32]> {
    let trimmed = url.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("p2p") {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next()?.trim();
    let hex = host.strip_suffix(".p2p").unwrap_or(host);
    decode_hex_32(hex)
}

fn encode_hex_32(bytes: &[u8; 32]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_32(s: &str) -> Option<[u8; 32]> {
    let raw = s.as_bytes();
    if raw.len() != 64 {
        return None;
    }
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (i, chunk) in raw.as_chunks::<2>().0.iter().enumerate() {
        out[i] = (nibble(chunk[0])? << 4) | nibble(chunk[1])?;
    }
    Some(out)
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::fmt;
    use std::io::{self, ErrorKind, Read, Write};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
    use std::time::{Duration, Instant};

    use opencode_p2p::{P2pClient, P2pStream, P2pTarget, ReadinessWaker};
    use tungstenite::client::IntoClientRequest;
    use tungstenite::http::HeaderValue;
    use tungstenite::protocol::{CloseFrame, WebSocketConfig};
    use tungstenite::stream::MaybeTlsStream;
    use tungstenite::{Message, WebSocket};
    use ureq::config::Config;
    use ureq::http::Uri;
    use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
    use ureq::unversioned::transport::time::{Duration as UreqDuration, Instant as UreqInstant};
    use ureq::unversioned::transport::{
        Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport,
    };

    use super::P2pServerConfig;
    use crate::client::Server;

    const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

    fn next_timeout_duration(timeout: NextTimeout) -> Option<Duration> {
        match timeout.after {
            UreqDuration::Exact(d) => Some(d),
            UreqDuration::NotHappening => None,
        }
    }

    fn connect_timeout_from_details(details: &ConnectionDetails<'_>) -> Duration {
        let mut timeout = details.timeout;
        if let (UreqDuration::Exact(limit), UreqInstant::Exact(now), UreqInstant::Exact(started)) =
            (timeout.after, (details.current_time)(), details.now)
        {
            timeout.after =
                UreqDuration::Exact(limit.saturating_sub(now.saturating_duration_since(started)));
        }
        next_timeout_duration(timeout).unwrap_or(DEFAULT_CONNECT_TIMEOUT)
    }

    #[derive(Debug, Default)]
    struct P2pHttpResolver;

    impl Resolver for P2pHttpResolver {
        fn resolve(
            &self,
            _uri: &Uri,
            _config: &Config,
            _timeout: NextTimeout,
        ) -> Result<ResolvedSocketAddrs, ureq::Error> {
            let mut out = self.empty();
            out.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 80));
            Ok(out)
        }
    }

    struct P2pHttpTransport {
        buffers: LazyBuffers,
        stream: P2pStream,
    }

    impl fmt::Debug for P2pHttpTransport {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("P2pHttpTransport")
                .field("stream_id", &self.stream.stream_id())
                .finish()
        }
    }

    impl Transport for P2pHttpTransport {
        fn buffers(&mut self) -> &mut dyn Buffers {
            &mut self.buffers
        }

        fn transmit_output(
            &mut self,
            amount: usize,
            timeout: NextTimeout,
        ) -> Result<(), ureq::Error> {
            self.stream.set_write_timeout(next_timeout_duration(timeout));
            let output = &self.buffers.output()[..amount];
            self.stream.write_all(output)?;
            self.stream.flush()?;
            Ok(())
        }

        fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
            self.stream.set_read_timeout(next_timeout_duration(timeout));
            let input = self.buffers.input_append_buf();
            let amount = self.stream.read(input)?;
            self.buffers.input_appended(amount);
            Ok(amount > 0)
        }

        fn is_open(&mut self) -> bool {
            self.stream.is_open()
        }

        fn is_tls(&self) -> bool {
            false
        }
    }

    struct P2pHttpConnector {
        target: P2pTarget,
        _fallback: net_trust::AgentConnector,
    }

    impl fmt::Debug for P2pHttpConnector {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("P2pHttpConnector").field("target", &self.target).finish()
        }
    }

    impl Connector<()> for P2pHttpConnector {
        type Out = Box<dyn Transport>;

        fn connect(
            &self,
            details: &ConnectionDetails<'_>,
            _chained: Option<()>,
        ) -> Result<Option<Self::Out>, ureq::Error> {
            let timeout = connect_timeout_from_details(details);
            let stream = P2pClient::shared()
                .open_http_stream(&self.target, timeout)
                .map_err(|err| ureq::Error::Io(err.to_io_error()))?;
            let buffers = LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            );
            Ok(Some(Box::new(P2pHttpTransport { buffers, stream })))
        }
    }

    /// Builds a `ureq::Agent` whose HTTP/1.1 requests run directly over pooled `blood-p2p`
    /// `opencode-http/1` streams with zero local proxy ports.
    pub(crate) fn p2p_agent(cfg: &P2pServerConfig, max_idle_connections: usize) -> ureq::Agent {
        p2p_agent_with_timeouts(
            cfg,
            max_idle_connections,
            None,
            None,
            None,
            crate::client::http::IDLE_REUSE,
        )
    }

    /// Builds a `ureq::Agent` over `blood-p2p` with explicit connect/header/per-read timeouts and
    /// idle connection pool policy (used by `preview.rs` and `browser_rpc/http.rs`).
    pub(crate) fn p2p_agent_with_timeouts(
        cfg: &P2pServerConfig,
        max_idle_connections: usize,
        timeout_connect: Option<Duration>,
        timeout_recv_response: Option<Duration>,
        timeout_per_read: Option<Duration>,
        max_idle_age: Duration,
    ) -> ureq::Agent {
        let mut builder = net_trust::agent_config_for("http://p2p.invalid")
            .http_status_as_error(false)
            .max_redirects(0)
            .max_idle_age(max_idle_age)
            .max_idle_connections(max_idle_connections)
            .max_idle_connections_per_host(max_idle_connections)
            .proxy(None);
        if timeout_connect.is_some() {
            builder = builder.timeout_connect(timeout_connect);
        }
        if timeout_recv_response.is_some() {
            builder = builder.timeout_recv_response(timeout_recv_response);
        }
        if timeout_per_read.is_some() {
            builder = builder.timeout_per_read(timeout_per_read);
        }
        let config = builder.build();
        let fallback = net_trust::connector_for(&config);
        ureq::Agent::with_parts(
            config,
            P2pHttpConnector { target: cfg.to_target(), _fallback: fallback },
            P2pHttpResolver,
        )
    }

    /// Native `tungstenite` WebSocket backed either by TCP/TLS or directly by a `blood-p2p`
    /// `opencode-http/1` stream.
    #[derive(Debug)]
    pub enum ClientWebSocket {
        Tcp(Box<WebSocket<MaybeTlsStream<TcpStream>>>),
        P2p(Box<WebSocket<P2pStream>>),
    }

    impl ClientWebSocket {
        pub fn read(&mut self) -> tungstenite::Result<Message> {
            match self {
                Self::Tcp(ws) => ws.read(),
                Self::P2p(ws) => ws.read(),
            }
        }

        pub fn send(&mut self, msg: Message) -> tungstenite::Result<()> {
            match self {
                Self::Tcp(ws) => ws.send(msg),
                Self::P2p(ws) => ws.send(msg),
            }
        }

        pub fn write(&mut self, msg: Message) -> tungstenite::Result<()> {
            match self {
                Self::Tcp(ws) => ws.write(msg),
                Self::P2p(ws) => ws.write(msg),
            }
        }

        pub fn flush(&mut self) -> tungstenite::Result<()> {
            match self {
                Self::Tcp(ws) => ws.flush(),
                Self::P2p(ws) => ws.flush(),
            }
        }

        pub fn close(&mut self, code: Option<CloseFrame>) -> tungstenite::Result<()> {
            match self {
                Self::Tcp(ws) => ws.close(code),
                Self::P2p(ws) => ws.close(code),
            }
        }

        /// Returns the underlying `TcpStream` for TCP/TLS sockets, or `None` for P2P sockets.
        pub fn tcp_ref(&self) -> Option<&TcpStream> {
            match self {
                Self::Tcp(ws) => match ws.get_ref() {
                    MaybeTlsStream::Plain(s) => Some(s),
                    MaybeTlsStream::Rustls(s) => Some(s.get_ref()),
                    #[allow(unreachable_patterns)]
                    _ => None,
                },
                Self::P2p(_) => None,
            }
        }

        /// Returns the underlying `P2pStream` for P2P sockets, or `None` for TCP/TLS sockets.
        pub fn p2p_ref(&self) -> Option<&P2pStream> {
            match self {
                Self::P2p(ws) => Some(ws.get_ref()),
                Self::Tcp(_) => None,
            }
        }

        pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
            match self {
                Self::Tcp(_) => match self.tcp_ref() {
                    Some(tcp) => tcp.set_nonblocking(nonblocking),
                    None => Ok(()),
                },
                Self::P2p(ws) => {
                    ws.get_ref().set_nonblocking(nonblocking);
                    Ok(())
                }
            }
        }

        pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            match self {
                Self::Tcp(_) => match self.tcp_ref() {
                    Some(tcp) => tcp.set_read_timeout(timeout),
                    None => Ok(()),
                },
                Self::P2p(ws) => {
                    ws.get_ref().set_read_timeout(timeout);
                    Ok(())
                }
            }
        }

        pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            match self {
                Self::Tcp(_) => match self.tcp_ref() {
                    Some(tcp) => tcp.set_write_timeout(timeout),
                    None => Ok(()),
                },
                Self::P2p(ws) => {
                    ws.get_ref().set_write_timeout(timeout);
                    Ok(())
                }
            }
        }

        pub fn set_readiness_waker(&self, waker: Option<ReadinessWaker>) {
            if let Self::P2p(ws) = self {
                ws.get_ref().set_readiness_waker(waker);
            }
        }

        pub fn p2p_has_readable(&self) -> bool {
            match self {
                Self::P2p(ws) => ws.get_ref().has_readable(),
                Self::Tcp(_) => false,
            }
        }
    }

    /// Opens a native WebSocket to `url` for `server`: directly over `blood-p2p` (`opencode-http/1`,
    /// zero `Authorization` header, zero local proxy ports) when `server` is P2P, or via TCP +
    /// `net_trust` TLS otherwise.
    pub fn connect_websocket(
        server: &Server,
        url: &str,
        config: Option<WebSocketConfig>,
        timeout: Duration,
        send_auth: bool,
    ) -> tungstenite::Result<ClientWebSocket> {
        let req = url.into_client_request()?;
        connect_websocket_request(server, req, config, timeout, send_auth)
    }

    /// Like [`connect_websocket`], accepting a pre-built upgrade request so callers can attach
    /// custom headers (such as `x-opencode-browser-ticket`).
    pub(crate) fn connect_websocket_request(
        server: &Server,
        mut req: tungstenite::handshake::client::Request,
        config: Option<WebSocketConfig>,
        timeout: Duration,
        send_auth: bool,
    ) -> tungstenite::Result<ClientWebSocket> {
        if let Some(p2p) = server.p2p_config() {
            let deadline = Instant::now() + timeout;
            let stream = P2pClient::shared()
                .open_http_stream(&p2p.to_target(), timeout)
                .map_err(|e| tungstenite::Error::Io(e.to_io_error()))?;
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(tungstenite::Error::Io(io::Error::new(
                    ErrorKind::TimedOut,
                    "p2p websocket handshake timed out",
                )));
            }
            stream.set_read_timeout(Some(rem));
            stream.set_write_timeout(Some(rem));
            let (ws, _) = tungstenite::client::client_with_config(req, stream, config).map_err(
                |err| match err {
                    tungstenite::HandshakeError::Failure(e) => e,
                    tungstenite::HandshakeError::Interrupted(_) => {
                        tungstenite::Error::Io(ErrorKind::WouldBlock.into())
                    }
                },
            )?;
            let wrapped = ClientWebSocket::P2p(Box::new(ws));
            wrapped.set_read_timeout(None)?;
            wrapped.set_write_timeout(None)?;
            return Ok(wrapped);
        }

        if send_auth
            && let Some(auth) = &server.auth
            && let Ok(val) = HeaderValue::from_str(auth)
        {
            req.headers_mut().insert("Authorization", val);
        }
        let uri = req.uri();
        let host = uri
            .host()
            .ok_or(tungstenite::Error::Url(tungstenite::error::UrlError::NoHostName))?;
        let host_bare = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
        let tls = uri.scheme_str().is_some_and(|s| s.eq_ignore_ascii_case("wss"));
        let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
        let addrs = net_trust::order_socket_addrs((host_bare, port).to_socket_addrs()?);
        if addrs.is_empty() {
            return Err(tungstenite::Error::Io(io::Error::new(
                ErrorKind::AddrNotAvailable,
                "no resolved socket address for websocket host",
            )));
        }
        let deadline = Instant::now() + timeout;
        let total = addrs.len();
        let mut last_err = None;
        let mut dialed = None;
        for (idx, addr) in addrs.into_iter().enumerate() {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                last_err = Some(io::Error::new(ErrorKind::TimedOut, "websocket connect timed out"));
                break;
            }
            let left = (total - idx).max(1) as u32;
            let slice = (rem / left).max(Duration::from_millis(250)).min(rem);
            match TcpStream::connect_timeout(&addr, slice) {
                Ok(s) => {
                    dialed = Some(s);
                    break;
                }
                Err(err) => last_err = Some(err),
            }
        }
        let tcp = match dialed {
            Some(s) => s,
            None => {
                return Err(tungstenite::Error::Io(last_err.unwrap_or_else(|| {
                    io::Error::new(ErrorKind::TimedOut, "websocket connect timed out")
                })));
            }
        };
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(tungstenite::Error::Io(io::Error::new(
                ErrorKind::TimedOut,
                "websocket handshake timed out",
            )));
        }
        tcp.set_nodelay(true).ok();
        tcp.set_read_timeout(Some(rem))?;
        tcp.set_write_timeout(Some(rem))?;
        let (ws, _) = tungstenite::client_tls_with_config(req, tcp, config, tls.then(net_trust::rustls_client_config).flatten().map(tungstenite::Connector::Rustls))
            .map_err(|err| match err {
                tungstenite::HandshakeError::Failure(e) => e,
                tungstenite::HandshakeError::Interrupted(_) => {
                    tungstenite::Error::Io(ErrorKind::WouldBlock.into())
                }
            })?;
        let wrapped = ClientWebSocket::Tcp(Box::new(ws));
        wrapped.set_read_timeout(None)?;
        wrapped.set_write_timeout(None)?;
        Ok(wrapped)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{ClientWebSocket, connect_websocket};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{connect_websocket_request, p2p_agent, p2p_agent_with_timeouts};
impl super::Server {
    /// A direct `blood-p2p` (`opencode-http/1`) server authenticated by its pinned Ed25519 peer
    /// key with zero local proxy ports and no HTTP `Authorization` header.
    pub fn p2p(config: P2pServerConfig) -> super::Server {
        let base = config.base_url();
        super::Server {
            agent: std::sync::Arc::new(std::sync::OnceLock::new()),
            transport: std::sync::Arc::default(),
            base,
            auth: None,
            media_refs: false,
            remote_files: true,
            scope: None,
            p2p: Some(std::sync::Arc::new(config)),
        }
    }

    /// True when this server talks over direct `blood-p2p` (`opencode-http/1`).
    pub fn is_p2p(&self) -> bool {
        self.p2p.is_some()
    }

    /// Direct P2P transport configuration, if this server uses `blood-p2p`.
    pub fn p2p_config(&self) -> Option<&P2pServerConfig> {
        self.p2p.as_deref()
    }

    /// Explicit transport mode of this server.
    pub fn transport(&self) -> ServerTransport {
        match &self.p2p {
            Some(cfg) => ServerTransport::P2p((**cfg).clone()),
            None => ServerTransport::Http,
        }
    }

    /// Opens a native WebSocket to `url` (directly over `blood-p2p` when P2P, else TCP/TLS).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn connect_websocket(
        &self,
        url: &str,
        config: Option<tungstenite::protocol::WebSocketConfig>,
        timeout: std::time::Duration,
    ) -> tungstenite::Result<ClientWebSocket> {
        connect_websocket(self, url, config, timeout, false)
    }
}