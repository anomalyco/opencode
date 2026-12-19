//! Native HTTP/1.1 `GET /api/event` dialer with bounded DNS, HTTP, HTTPS and SOCKS5 proxy support
//! (Settings › Network, else `ureq::Proxy::try_from_env` + `NO_PROXY`), `net_trust` TLS, and
//! non-blocking handoff to `opencode-events-rune`.
//!
//! A proxied stream resolves the proxy's address and nothing else, leaving the server's host name
//! for the proxy to look up.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use base64::Engine as _;
use rune_core::time::Instant;
use rune_deflate::{Decoder, Format};

use super::framing::{ChunkState, ChunkStep, down};
use crate::client::polled::SseTransport;
use crate::client::{Server, http, split_base_query, worker};
use crate::wire_error::{WireError, WireKind};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const ERROR_BODY_LIMIT: usize = 64 << 10;
const MAX_INTERIM_RESPONSES: usize = 8;

/// Negotiated `Content-Encoding` for an `/api/event` HTTP/1.1 response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::client) enum ContentEncoding {
    Identity,
    Gzip,
}

/// Handshaked non-blocking `/api/event` stream ready to attach to the shared poller reactor.
pub(in crate::client) struct ConnectedSse {
    pub transport: SseTransport,
    pub leftover: Vec<u8>,
    pub chunk_state: ChunkState,
    pub encoding: ContentEncoding,
    pub handshake_deadline: Instant,
}

struct ParsedBase {
    tls: bool,
    host_header: String,
    connect_host: String,
    port: u16,
    path_prefix: String,
    query: String,
}

impl ParsedBase {
    /// Builds an origin-form request target (`/{path}[?query]`), stripping `#fragment`,
    /// avoiding `//` at the join, and preserving any base query ahead of `path`'s query.
    fn origin_target(&self, path: &str) -> String {
        let (route, route_query) = split_base_query(path);
        let base_path = format!("{}/{}", self.path_prefix, route.trim_start_matches('/'));
        match (self.query.is_empty(), route_query.is_empty()) {
            (true, true) => base_path,
            (false, true) => format!("{base_path}?{}", self.query),
            (true, false) => format!("{base_path}?{route_query}"),
            (false, false) => format!("{base_path}?{}&{route_query}", self.query),
        }
    }
}

struct ResponseHead {
    status: u16,
    content_type: String,
    location: Option<String>,
    chunked: bool,
    content_length: Option<u64>,
    encoding: ContentEncoding,
}

/// Opens a blocking TCP + optional proxy/TLS (`net_trust`) connection to `server`'s `/api/event`
/// endpoint, validates the `HTTP/1.1 200 text/event-stream` response headers within
/// `CONNECT_TIMEOUT` (2 s), switches the socket to non-blocking mode, and returns it ready for
/// the shared `opencode-events-rune` reactor.
pub(in crate::client) fn dial_sse(server: &Server) -> Result<ConnectedSse, WireError> {
    let deadline = Instant::now() + worker::CONNECT_TIMEOUT;
    let parsed = parse_base(&server.base)?;
    if let Some(auth) = &server.auth
        && auth.bytes().any(|b| b == b'\r' || b == b'\n')
    {
        return Err(down(WireKind::Other("invalid Authorization header".into())));
    }

    let (mut transport, request_target, proxy_auth) = match select_proxy(&server.base) {
        Some(proxy) => connect_via_proxy(&proxy, &parsed, deadline)?,
        None => {
            let transport = connect_direct(&parsed, deadline)?;
            (transport, parsed.origin_target("/api/event"), None)
        }
    };

    let mut req = String::with_capacity(224);
    req.push_str("GET ");
    req.push_str(&request_target);
    req.push_str(" HTTP/1.1\r\nHost: ");
    req.push_str(&parsed.host_header);
    req.push_str("\r\nAccept: text/event-stream\r\nCache-Control: no-cache\r\nAccept-Encoding: gzip, identity\r\nConnection: close\r\n");
    if let Some(pa) = &proxy_auth {
        req.push_str("Proxy-Authorization: ");
        req.push_str(pa);
        req.push_str("\r\n");
    }
    if let Some(auth) = &server.auth {
        req.push_str("Authorization: ");
        req.push_str(auth);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");
    write_all_deadline(&mut transport, req.as_bytes(), deadline)?;

    let (head, leftover) = read_final_response_head(&mut transport, deadline)?;
    let chunk_state = if head.chunked {
        ChunkState::chunked()
    } else {
        ChunkState::identity(head.content_length)
    };

    if head.status != 200 {
        let body = if matches!(head.status, 204 | 304) || (300..=399).contains(&head.status) {
            Vec::new()
        } else {
            read_error_body(&mut transport, &leftover, chunk_state, head.encoding, deadline)
        };
        let answer = http::Answer {
            status: head.status,
            content_type: head.content_type,
            location: head.location,
            body,
            first_byte: Instant::now(),
        };
        return Err(answer
            .json("GET", "/api/event")
            .err()
            .unwrap_or_else(|| down(WireKind::Shape("an empty answer".into()))));
    }

    if !head.content_type.trim_start().to_ascii_lowercase().starts_with("text/event-stream") {
        return Err(down(WireKind::NotOpenCode {
            status: 200,
            what: http::kind_of(&head.content_type, false),
        }));
    }

    let tcp = transport.tcp();
    tcp.set_read_timeout(None).ok();
    tcp.set_write_timeout(None).ok();
    if let Err(err) = tcp.set_nonblocking(true) {
        return Err(down(WireKind::Other(format!("failed to set SSE socket non-blocking: {err}"))));
    }

    Ok(ConnectedSse { transport, leftover, chunk_state, encoding: head.encoding, handshake_deadline: deadline })
}

/// The proxy this stream goes through: Settings › Network's when its switch is on, and otherwise
/// the environment's, bypass list applied either way (`crates/net-trust/src/proxy.rs`). Whichever
/// it is, `connect_via_proxy` goes through it or fails: the stream reconnects and reports a proxy
/// it cannot use rather than dialing around it.
fn select_proxy(base: &str) -> Option<ureq::Proxy> {
    if http::loopback(base) {
        return None;
    }
    net_trust::proxy::for_url(base)
}

fn proxy_auth_header(proxy: &ureq::Proxy) -> Option<String> {
    if proxy.username().is_none() && proxy.password().is_none() {
        return None;
    }
    let creds = format!("{}:{}", proxy.username().unwrap_or(""), proxy.password().unwrap_or(""));
    Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(creds.as_bytes())))
}

fn connect_direct(parsed: &ParsedBase, deadline: Instant) -> Result<SseTransport, WireError> {
    let addrs = resolve_addrs_bounded(&parsed.connect_host, parsed.port, deadline)?;
    let tcp = connect_tcp(&addrs, deadline)?;
    tcp.set_nodelay(true).ok();
    if parsed.tls {
        let rem = remaining(deadline)?;
        let tls = net_trust::TlsTcpStream::connect(tcp, &parsed.connect_host, rem).map_err(map_tls_err)?;
        Ok(SseTransport::Tls(Box::new(tls)))
    } else {
        Ok(SseTransport::Plain(tcp))
    }
}

fn connect_via_proxy(
    proxy: &ureq::Proxy,
    parsed: &ParsedBase,
    deadline: Instant,
) -> Result<(SseTransport, String, Option<String>), WireError> {
    let raw_host = proxy.host();
    let proxy_host = raw_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw_host);
    let addrs = resolve_addrs_bounded(proxy_host, proxy.port(), deadline)?;
    let mut tcp = connect_tcp(&addrs, deadline)?;
    tcp.set_nodelay(true).ok();
    let proxy_auth = proxy_auth_header(proxy);

    match (proxy.protocol(), parsed.tls) {
        (ureq::ProxyProtocol::Http, true) => {
            let authority = if parsed.connect_host.contains(':') {
                format!("[{}]:{}", parsed.connect_host, parsed.port)
            } else {
                format!("{}:{}", parsed.connect_host, parsed.port)
            };
            let mut req = String::with_capacity(128);
            req.push_str("CONNECT ");
            req.push_str(&authority);
            req.push_str(" HTTP/1.1\r\nHost: ");
            req.push_str(&authority);
            req.push_str("\r\n");
            if let Some(pa) = &proxy_auth {
                req.push_str("Proxy-Authorization: ");
                req.push_str(pa);
                req.push_str("\r\n");
            }
            req.push_str("\r\n");

            let mut plain = SseTransport::Plain(tcp);
            write_all_deadline(&mut plain, req.as_bytes(), deadline)?;
            let (head, leftover) = read_final_response_head(&mut plain, deadline)?;
            if !(200..=299).contains(&head.status) {
                let answer = http::Answer {
                    status: head.status,
                    content_type: head.content_type,
                    location: head.location,
                    body: Vec::new(),
                    first_byte: Instant::now(),
                };
                return Err(answer
                    .json("GET", "/api/event")
                    .err()
                    .unwrap_or_else(|| down(WireKind::Other(format!("proxy CONNECT failed: HTTP {}", head.status)))));
            }
            if !leftover.is_empty() {
                return Err(down(WireKind::Dropped("unexpected bytes after proxy CONNECT".into())));
            }
            let SseTransport::Plain(tcp) = plain else { unreachable!() };
            let rem = remaining(deadline)?;
            let tls = net_trust::TlsTcpStream::connect(tcp, &parsed.connect_host, rem).map_err(map_tls_err)?;
            Ok((SseTransport::Tls(Box::new(tls)), parsed.origin_target("/api/event"), None))
        }
        (ureq::ProxyProtocol::Http, false) => {
            let target = format!("http://{}{}", parsed.host_header, parsed.origin_target("/api/event"));
            Ok((SseTransport::Plain(tcp), target, proxy_auth))
        }
        (ureq::ProxyProtocol::Https, false) => {
            let rem = remaining(deadline)?;
            let tls = net_trust::TlsTcpStream::connect(tcp, proxy_host, rem).map_err(map_tls_err)?;
            let target = format!("http://{}{}", parsed.host_header, parsed.origin_target("/api/event"));
            Ok((SseTransport::Tls(Box::new(tls)), target, proxy_auth))
        }
        // A SOCKS proxy has no CONNECT to borrow, so net-trust does its handshake instead. What
        // comes back is a tunnel to the server, which from here on reads exactly like a direct
        // connection: the request is origin-form and any TLS goes on top of it.
        (ureq::ProxyProtocol::Socks5 | ureq::ProxyProtocol::Socks5h, tls) => {
            net_trust::proxy::socks5_handshake(&mut tcp, proxy, &parsed.connect_host, parsed.port, remaining(deadline)?)
                .map_err(|e| down(WireKind::Other(e.to_string())))?;
            let transport = if tls {
                let rem = remaining(deadline)?;
                SseTransport::Tls(Box::new(
                    net_trust::TlsTcpStream::connect(tcp, &parsed.connect_host, rem).map_err(map_tls_err)?,
                ))
            } else {
                SseTransport::Plain(tcp)
            };
            Ok((transport, parsed.origin_target("/api/event"), None))
        }
        (proto, _) => Err(down(WireKind::Other(format!("unsupported proxy protocol {proto:?} for SSE")))),
    }
}

fn remaining(deadline: Instant) -> Result<Duration, WireError> {
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() { Err(down(WireKind::TimedOut)) } else { Ok(rem) }
}

fn parse_base(base: &str) -> Result<ParsedBase, WireError> {
    let trimmed = base.trim();
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return Err(down(WireKind::Other("invalid control or whitespace characters in server URL".into())));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(down(WireKind::Other(format!("invalid server URL: {trimmed}"))));
    };
    let (tls, default_port) = if scheme.eq_ignore_ascii_case("http") {
        (false, 80u16)
    } else if scheme.eq_ignore_ascii_case("https") {
        (true, 443u16)
    } else {
        return Err(down(WireKind::Other(format!("unsupported URL scheme: {scheme}"))));
    };

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let (path_raw, query) = split_base_query(&rest[authority_end..]);
    let path_prefix = path_raw.trim_end_matches('/').to_owned();
    let query = query.to_owned();
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if host_port.is_empty() {
        return Err(down(WireKind::Other(format!("missing host in server URL: {trimmed}"))));
    }

    let (connect_host, port) = if let Some(after_open) = host_port.strip_prefix('[') {
        let Some((host, after_close)) = after_open.split_once(']') else {
            return Err(down(WireKind::Other(format!("malformed IPv6 host: {host_port}"))));
        };
        let port = if let Some(p) = after_close.strip_prefix(':') {
            p.parse::<u16>().map_err(|_| down(WireKind::Other(format!("invalid port in server URL: {host_port}"))))?
        } else if after_close.is_empty() {
            default_port
        } else {
            return Err(down(WireKind::Other(format!("malformed authority: {host_port}"))));
        };
        (host.to_owned(), port)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        let port = p.parse::<u16>().map_err(|_| down(WireKind::Other(format!("invalid port in server URL: {host_port}"))))?;
        (h.to_owned(), port)
    } else {
        (host_port.to_owned(), default_port)
    };

    if connect_host.is_empty() {
        return Err(down(WireKind::Other(format!("missing host in server URL: {trimmed}"))));
    }
    Ok(ParsedBase { tls, host_header: host_port.to_owned(), connect_host, port, path_prefix, query })
}

fn resolve_addrs_bounded(host: &str, port: u16, deadline: Instant) -> Result<Vec<SocketAddr>, WireError> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ]);
    }
    let rem = remaining(deadline)?;
    let host_owned = host.to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    if rune_core::task::spawn("opencode-sse-dns", move || {
        let res = (host_owned.as_str(), port).to_socket_addrs().map(Iterator::collect::<Vec<_>>);
        tx.send(res).ok();
    })
    .is_ok()
    {
        match rx.recv_timeout(rem) {
            Ok(Ok(addrs)) if !addrs.is_empty() => Ok(net_trust::order_socket_addrs(addrs)),
            Ok(_) | Err(RecvTimeoutError::Disconnected) => Err(down(WireKind::Unreachable("host not found".into()))),
            Err(RecvTimeoutError::Timeout) => Err(down(WireKind::TimedOut)),
        }
    } else {
        let addrs: Vec<SocketAddr> = (host, port)
            .to_socket_addrs()
            .map_err(|_| down(WireKind::Unreachable("host not found".into())))?
            .collect();
        if addrs.is_empty() {
            return Err(down(WireKind::Unreachable("host not found".into())));
        }
        Ok(net_trust::order_socket_addrs(addrs))
    }
}

fn connect_tcp(addrs: &[SocketAddr], deadline: Instant) -> Result<TcpStream, WireError> {
    let mut last_err: Option<io::Error> = None;
    for (idx, addr) in addrs.iter().enumerate() {
        let rem = remaining(deadline)?;
        let left = (addrs.len() - idx) as u32;
        let slice = if left > 1 { (rem / left).max(Duration::from_millis(500)).min(rem) } else { rem };
        match TcpStream::connect_timeout(addr, slice) {
            Ok(tcp) => return Ok(tcp),
            Err(err) => last_err = Some(err),
        }
    }
    Err(match last_err {
        Some(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => down(WireKind::TimedOut),
        Some(err) => down(WireKind::Unreachable(err.to_string())),
        None => down(WireKind::Unreachable("no connection".into())),
    })
}

fn map_io_err(err: io::Error) -> WireKind {
    match err.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => WireKind::TimedOut,
        ErrorKind::ConnectionRefused
        | ErrorKind::AddrNotAvailable
        | ErrorKind::NetworkUnreachable
        | ErrorKind::HostUnreachable
        | ErrorKind::NetworkDown => WireKind::Unreachable(err.to_string()),
        _ => WireKind::Dropped(err.to_string()),
    }
}

fn map_tls_err(err: net_trust::TlsConnectError) -> WireError {
    match err {
        net_trust::TlsConnectError::InvalidHost => down(WireKind::Tls("invalid TLS server name".into())),
        net_trust::TlsConnectError::Tls(msg) => down(WireKind::Tls(msg)),
        net_trust::TlsConnectError::Io(io_err) => down(map_io_err(io_err)),
    }
}

fn write_all_deadline(transport: &mut SseTransport, mut data: &[u8], deadline: Instant) -> Result<(), WireError> {
    while !data.is_empty() {
        let rem = remaining(deadline)?;
        transport.tcp().set_write_timeout(Some(rem)).ok();
        match transport.write(data) {
            Ok(0) => return Err(down(WireKind::Dropped("connection closed while sending request".into()))),
            Ok(n) => data = &data[n..],
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(down(map_io_err(err))),
        }
    }
    loop {
        let rem = remaining(deadline)?;
        transport.tcp().set_write_timeout(Some(rem)).ok();
        match transport.flush() {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(down(map_io_err(err))),
        }
    }
}

fn find_header_end(buf: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from.saturating_sub(3);
    while i + 1 < buf.len() {
        if buf[i] == b'\r' && i + 3 < buf.len() && &buf[i..i + 4] == b"\r\n\r\n" {
            return Some((i, i + 4));
        }
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, i + 2));
        }
        i += 1;
    }
    None
}

fn read_final_response_head(
    transport: &mut SseTransport,
    deadline: Instant,
) -> Result<(ResponseHead, Vec<u8>), WireError> {
    let mut buf = Vec::with_capacity(2048);
    for _ in 0..=MAX_INTERIM_RESPONSES {
        let (head, leftover) = read_one_response_head(transport, &mut buf, deadline)?;
        if !(100..=199).contains(&head.status) || head.status == 101 {
            return Ok((head, leftover));
        }
        buf = leftover;
    }
    Err(down(WireKind::NotOpenCode { status: 100, what: "too many informational responses".into() }))
}

fn read_one_response_head(
    transport: &mut SseTransport,
    buf: &mut Vec<u8>,
    deadline: Instant,
) -> Result<(ResponseHead, Vec<u8>), WireError> {
    if let Some((head_end, body_start)) = find_header_end(buf, 0) {
        if head_end > MAX_HEADER_BYTES {
            return Err(down(WireKind::Other("response headers too large".into())));
        }
        let head = parse_response_head(&buf[..head_end])?;
        return Ok((head, buf[body_start..].to_vec()));
    }
    let mut tmp = [0u8; 4096];
    loop {
        let rem = remaining(deadline)?;
        transport.tcp().set_read_timeout(Some(rem)).ok();
        match transport.read(&mut tmp) {
            Ok(0) => return Err(down(WireKind::Dropped("the stream ended before headers".into()))),
            Ok(n) => {
                let prev = buf.len();
                buf.extend_from_slice(&tmp[..n]);
                if let Some((head_end, body_start)) = find_header_end(buf, prev) {
                    if head_end > MAX_HEADER_BYTES {
                        return Err(down(WireKind::Other("response headers too large".into())));
                    }
                    let head = parse_response_head(&buf[..head_end])?;
                    return Ok((head, buf[body_start..].to_vec()));
                }
                if buf.len() > MAX_HEADER_BYTES + 4 {
                    return Err(down(WireKind::Other("response headers too large".into())));
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(down(map_io_err(err))),
        }
    }
}

fn parse_response_head(raw: &[u8]) -> Result<ResponseHead, WireError> {
    let mut lines = raw.split(|&b| b == b'\n');
    let first = lines.next().map(|l| l.strip_suffix(b"\r").unwrap_or(l)).unwrap_or(&[]);
    let status = parse_status_line(first)?;
    let mut content_type = String::new();
    let mut location = None;
    let mut chunked = false;
    let mut content_length = None;
    let mut encoding = None;

    for line in lines {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|&b| b == b':') else { continue };
        let name = line[..colon].trim_ascii();
        let val = line[colon + 1..].trim_ascii();
        if name.eq_ignore_ascii_case(b"content-type") {
            content_type = String::from_utf8_lossy(val).into_owned();
        } else if name.eq_ignore_ascii_case(b"location") {
            location = Some(String::from_utf8_lossy(val).into_owned());
        } else if name.eq_ignore_ascii_case(b"transfer-encoding") {
            chunked |= std::str::from_utf8(val)
                .ok()
                .is_some_and(|s| s.split(',').any(|tok| tok.trim().eq_ignore_ascii_case("chunked")));
        } else if name.eq_ignore_ascii_case(b"content-length")
            && let Ok(s) = std::str::from_utf8(val)
            && let Ok(n) = s.parse::<u64>()
        {
            content_length = Some(n);
        } else if name.eq_ignore_ascii_case(b"content-encoding") {
            let s = std::str::from_utf8(val)
                .map_err(|_| down(WireKind::Other("invalid Content-Encoding header".into())))?;
            for tok in s.split(',') {
                let tok = tok.trim();
                if tok.is_empty() {
                    continue;
                }
                let next = if tok.eq_ignore_ascii_case("gzip") {
                    ContentEncoding::Gzip
                } else if tok.eq_ignore_ascii_case("identity") {
                    ContentEncoding::Identity
                } else {
                    return Err(down(WireKind::Other(format!("unsupported SSE Content-Encoding: {tok}"))));
                };
                if encoding.replace(next).is_some() {
                    return Err(down(WireKind::Other(format!("unsupported stacked SSE Content-Encoding: {s}"))));
                }
            }
        }
    }
    Ok(ResponseHead {
        status,
        content_type,
        location,
        chunked,
        content_length,
        encoding: encoding.unwrap_or(ContentEncoding::Identity),
    })
}

fn parse_status_line(line: &[u8]) -> Result<u16, WireError> {
    if !line.starts_with(b"HTTP/") {
        return Err(down(WireKind::NotOpenCode { status: 0, what: "an invalid HTTP response".into() }));
    }
    let Some(sp) = line.iter().position(|&b| b == b' ') else {
        return Err(down(WireKind::NotOpenCode { status: 0, what: "an invalid HTTP status line".into() }));
    };
    let rest = &line[sp + 1..];
    let code_end = rest.iter().position(|&b| b == b' ').unwrap_or(rest.len());
    let code_bytes = &rest[..code_end];
    if code_bytes.len() != 3 {
        return Err(down(WireKind::NotOpenCode { status: 0, what: "an invalid HTTP status code".into() }));
    }
    std::str::from_utf8(code_bytes)
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&s| (100..=599).contains(&s))
        .ok_or_else(|| down(WireKind::NotOpenCode { status: 0, what: "an invalid HTTP status code".into() }))
}

fn push_error_body(body: &mut Vec<u8>, slice: &[u8]) -> Result<bool, WireError> {
    let space = ERROR_BODY_LIMIT.saturating_sub(body.len());
    let take = slice.len().min(space);
    body.extend_from_slice(&slice[..take]);
    Ok(body.len() < ERROR_BODY_LIMIT)
}

fn read_error_body(
    transport: &mut SseTransport,
    leftover: &[u8],
    mut chunk_state: ChunkState,
    encoding: ContentEncoding,
    deadline: Instant,
) -> Vec<u8> {
    let mut body = Vec::new();
    if !leftover.is_empty() {
        match chunk_state.feed(leftover, &mut |slice| push_error_body(&mut body, slice)) {
            Ok(ChunkStep::Continue) => {}
            Ok(ChunkStep::Stopped | ChunkStep::Eof) | Err(_) => return decode_error_body(body, encoding),
        }
    }
    if chunk_state == ChunkState::Eof || body.len() >= ERROR_BODY_LIMIT {
        return decode_error_body(body, encoding);
    }
    let mut tmp = [0u8; 4096];
    while body.len() < ERROR_BODY_LIMIT && chunk_state != ChunkState::Eof {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() { break; }
        transport.tcp().set_read_timeout(Some(rem)).ok();
        match transport.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => match chunk_state.feed(&tmp[..n], &mut |slice| push_error_body(&mut body, slice)) {
                Ok(ChunkStep::Continue) => {}
                Ok(ChunkStep::Stopped | ChunkStep::Eof) | Err(_) => break,
            },
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    decode_error_body(body, encoding)
}

fn decode_error_body(body: Vec<u8>, encoding: ContentEncoding) -> Vec<u8> {
    if encoding != ContentEncoding::Gzip || body.is_empty() {
        return body;
    }
    let mut decoded = Vec::new();
    let mut decoder = Decoder::new(body.as_slice(), Format::Gzip).take(ERROR_BODY_LIMIT as u64 + 1);
    match decoder.read_to_end(&mut decoded) {
        Ok(_) => {
            decoded.truncate(ERROR_BODY_LIMIT);
            decoded
        }
        Err(_) => Vec::new(),
    }
}
