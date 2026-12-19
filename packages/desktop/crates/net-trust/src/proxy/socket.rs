//! A TCP connection to a host, through the configured proxy whenever one applies.
//!
//! For the dialers that open their own socket instead of handing a URL to a ureq agent: the
//! WebSockets a plugin opens, the browser stream tunnel, and the event stream. What comes back is
//! a tunnel that ends at `host:port` and carries nothing else, so a caller reads and writes it as
//! if it had dialed the host itself.
//!
//! The host name goes to the proxy either way and never to a resolver here: an `http://` proxy is
//! asked to `CONNECT` to the name, and a `socks5://` one is handed the name as a name
//! (RFC 1928 `ATYP 0x03`). Only the proxy's own address is looked up on this computer.
//!
//! An `https://` proxy speaks TLS on the socket itself, which leaves no plain stream to hand back,
//! so [`dial`] refuses it rather than connecting around it.

use std::io::{Error, ErrorKind, Read, Result, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use base64::Engine;

/// Connects to `host:port` for a connection to `url`, through the proxy that URL takes.
///
/// `url` picks the route and `host:port` is where the tunnel ends; both name the same server for
/// every caller here, and the pair stays split because a bypass list matches a URL's host while
/// the socket needs the port the caller has already worked out.
pub fn dial(url: &str, host: &str, port: u16, timeout: Duration) -> Result<TcpStream> {
    let deadline = Instant::now() + timeout;
    // This machine never goes through a proxy, whatever the environment says, matching the bypass
    // list `configured` attaches and what spawned processes are told.
    if local(host) {
        return connect(host, port, deadline);
    }
    let Some(proxy) = super::for_url(url) else {
        return connect(host, port, deadline);
    };
    let mut tcp = connect(proxy.host(), proxy.port(), deadline)?;
    tcp.set_nodelay(true).ok();
    match proxy.protocol() {
        ureq::ProxyProtocol::Socks5 | ureq::ProxyProtocol::Socks5h => {
            socks5_handshake(&mut tcp, &proxy, host, port, left(deadline)?)?;
        }
        ureq::ProxyProtocol::Http => {
            tcp.set_read_timeout(Some(left(deadline)?)).ok();
            tcp.set_write_timeout(Some(left(deadline)?)).ok();
            let tunnelled = http_connect(&mut tcp, &proxy, host, port);
            tcp.set_read_timeout(None).ok();
            tcp.set_write_timeout(None).ok();
            tunnelled?;
        }
        other => {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("a {other:?} proxy cannot carry this connection, and it is not made without one"),
            ));
        }
    }
    Ok(tcp)
}

/// Asks a SOCKS5 proxy on an already-connected socket for a tunnel to `host:port`, leaving the
/// socket ready to carry the connection itself.
///
/// A name is sent as a name, so the proxy is the one that resolves it. The socket's timeouts are
/// the handshake's while it lasts and cleared afterwards, the way a freshly connected one arrives.
pub fn socks5_handshake(
    tcp: &mut TcpStream,
    proxy: &ureq::Proxy,
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<()> {
    if timeout.is_zero() {
        return Err(Error::new(ErrorKind::TimedOut, "ran out of time reaching the proxy"));
    }
    tcp.set_read_timeout(Some(timeout)).ok();
    tcp.set_write_timeout(Some(timeout)).ok();
    let tunnelled = greet(tcp, proxy).and_then(|()| request(tcp, host, port));
    tcp.set_read_timeout(None).ok();
    tcp.set_write_timeout(None).ok();
    tunnelled
}

/// Whether `host` is this machine, which a proxy is never asked about.
fn local(host: &str) -> bool {
    let bare = host.strip_prefix('[').and_then(|inner| inner.strip_suffix(']')).unwrap_or(host);
    match bare.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => {
            bare.eq_ignore_ascii_case("localhost")
                || bare
                    .rsplit_once('.')
                    .is_some_and(|(head, tail)| !head.is_empty() && tail.eq_ignore_ascii_case("localhost"))
        }
    }
}

/// The least time one address gets to answer, however many a name has.
const MIN_ADDR_WAIT: Duration = Duration::from_secs(2);

/// The first address of `host:port` that answers. For a proxied connection the proxy's own address
/// is the only one this reaches, because the destination's name is the proxy's to look up.
fn connect(host: &str, port: u16, deadline: Instant) -> Result<TcpStream> {
    let bare = host.strip_prefix('[').and_then(|inner| inner.strip_suffix(']')).unwrap_or(host);
    let addrs = match bare.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => interleaved((bare, port).to_socket_addrs()?),
    };
    let mut untried = u32::try_from(addrs.len()).unwrap_or(u32::MAX).max(1);
    let mut last = Error::new(ErrorKind::AddrNotAvailable, format!("no address for {host}:{port}"));
    for addr in addrs {
        // Each address gets its share of what is left, so the last one still gets a turn.
        let left = left(deadline)?;
        let wait = left.checked_div(untried).unwrap_or(left).max(MIN_ADDR_WAIT).min(left);
        untried = untried.saturating_sub(1);
        match TcpStream::connect_timeout(&addr, wait) {
            Ok(tcp) => return Ok(tcp),
            Err(err) => last = err,
        }
    }
    Err(last)
}

/// The two address families in turn, keeping the one the resolver put first first, so a family
/// that is routed nowhere costs one attempt instead of all of them.
fn interleaved(addrs: impl Iterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let addrs = addrs.collect::<Vec<_>>();
    let Some(preferred) = addrs.first().map(SocketAddr::is_ipv4) else {
        return addrs;
    };
    let (first, second): (Vec<_>, Vec<_>) = addrs.into_iter().partition(|addr| addr.is_ipv4() == preferred);
    let mut out = Vec::with_capacity(first.len() + second.len());
    let mut first = first.into_iter();
    let mut second = second.into_iter();
    loop {
        match (first.next(), second.next()) {
            (None, None) => return out,
            (one, other) => out.extend(one.into_iter().chain(other)),
        }
    }
}

fn left(deadline: Instant) -> Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(Error::new(ErrorKind::TimedOut, "ran out of time connecting through the proxy"));
    }
    Ok(left)
}

/// Asks an HTTP proxy to tunnel to `host:port`, which is also what keeps the name off this
/// computer: the proxy resolves what it reads here.
fn http_connect(tcp: &mut TcpStream, proxy: &ureq::Proxy, host: &str, port: u16) -> Result<()> {
    let authority = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut ask = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if proxy.username().is_some() || proxy.password().is_some() {
        let credentials =
            format!("{}:{}", proxy.username().unwrap_or_default(), proxy.password().unwrap_or_default());
        ask.push_str("Proxy-Authorization: Basic ");
        ask.push_str(&base64::engine::general_purpose::STANDARD.encode(credentials));
        ask.push_str("\r\n");
    }
    ask.push_str("\r\n");
    tcp.write_all(ask.as_bytes())?;

    // A byte at a time, so none of what the server sends behind the proxy's answer is read off the
    // tunnel before the caller owns it.
    let mut head = Vec::with_capacity(96);
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() == 8192 {
            return Err(Error::other("the proxy answered CONNECT with an oversized head"));
        }
        if tcp.read(&mut byte)? == 0 {
            return Err(Error::new(ErrorKind::UnexpectedEof, "the proxy closed the connection during CONNECT"));
        }
        head.push(byte[0]);
    }
    let status = String::from_utf8_lossy(&head)
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or_default();
    if !(200..=299).contains(&status) {
        return Err(Error::other(format!("the proxy refused to connect to {authority}: HTTP {status}")));
    }
    Ok(())
}

/// Version 5, then the ways we can prove who we are: none, and a user name when there is one.
fn greet(tcp: &mut TcpStream, proxy: &ureq::Proxy) -> Result<()> {
    let user = proxy.username().unwrap_or_default();
    let password = proxy.password().unwrap_or_default();
    let named = !user.is_empty() || !password.is_empty();
    tcp.write_all(if named { &[5u8, 2, 0, 2][..] } else { &[5u8, 1, 0][..] })?;
    let mut picked = [0u8; 2];
    tcp.read_exact(&mut picked)?;
    if picked[0] != 5 {
        return Err(Error::other("the proxy did not answer as SOCKS5"));
    }
    match picked[1] {
        0 => Ok(()),
        2 if named => sign_in(tcp, user, password),
        0xFF => Err(Error::new(ErrorKind::PermissionDenied, "the proxy took none of the ways offered to sign in")),
        other => Err(Error::other(format!("the proxy asked to sign in a way this does not support ({other})"))),
    }
}

/// RFC 1929: a version byte, then each string with its length in front of it.
fn sign_in(tcp: &mut TcpStream, user: &str, password: &str) -> Result<()> {
    let (Ok(user_len), Ok(password_len)) = (u8::try_from(user.len()), u8::try_from(password.len())) else {
        return Err(Error::other("the proxy user name or password is too long for SOCKS5"));
    };
    let mut hello = Vec::with_capacity(3 + user.len() + password.len());
    hello.push(1);
    hello.push(user_len);
    hello.extend_from_slice(user.as_bytes());
    hello.push(password_len);
    hello.extend_from_slice(password.as_bytes());
    tcp.write_all(&hello)?;
    let mut answer = [0u8; 2];
    tcp.read_exact(&mut answer)?;
    if answer[1] != 0 {
        return Err(Error::new(ErrorKind::PermissionDenied, "the proxy turned down the user name and password"));
    }
    Ok(())
}

/// RFC 1928 `CONNECT`, with the destination as a name whenever it is one.
fn request(tcp: &mut TcpStream, host: &str, port: u16) -> Result<()> {
    let bare = host.strip_prefix('[').and_then(|inner| inner.strip_suffix(']')).unwrap_or(host);
    let mut ask = Vec::with_capacity(22);
    ask.extend_from_slice(&[5, 1, 0]);
    match bare.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            ask.push(1);
            ask.extend_from_slice(&ip.octets());
        }
        Ok(IpAddr::V6(ip)) => {
            ask.push(4);
            ask.extend_from_slice(&ip.octets());
        }
        Err(_) if bare.is_empty() => return Err(Error::other("a SOCKS5 proxy needs a host to connect to")),
        Err(_) => {
            let Ok(len) = u8::try_from(bare.len()) else {
                return Err(Error::other(format!("{host} is too long to send to a SOCKS5 proxy")));
            };
            ask.push(3);
            ask.push(len);
            ask.extend_from_slice(bare.as_bytes());
        }
    }
    ask.extend_from_slice(&port.to_be_bytes());
    tcp.write_all(&ask)?;

    let mut answer = [0u8; 4];
    tcp.read_exact(&mut answer)?;
    if answer[0] != 5 {
        return Err(Error::other("the proxy did not answer as SOCKS5"));
    }
    if answer[1] != 0 {
        return Err(refused(answer[1], host, port));
    }
    // The address the proxy bound arrives ahead of the tunnel, so it has to come off the socket
    // before the caller's own bytes start.
    let bound = match answer[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut len = [0u8; 1];
            tcp.read_exact(&mut len)?;
            usize::from(len[0])
        }
        other => return Err(Error::other(format!("the proxy answered with an address of an unknown kind ({other})"))),
    };
    let mut bound = vec![0u8; bound + 2];
    tcp.read_exact(&mut bound)
}

/// Why a SOCKS5 proxy would not make the connection (RFC 1928 §6).
fn refused(code: u8, host: &str, port: u16) -> Error {
    let (kind, why) = match code {
        2 => (ErrorKind::PermissionDenied, "its rules do not allow it"),
        3 => (ErrorKind::NetworkUnreachable, "the network is unreachable from there"),
        4 => (ErrorKind::HostUnreachable, "the host is unreachable from there"),
        5 => (ErrorKind::ConnectionRefused, "the host refused the connection"),
        6 => (ErrorKind::TimedOut, "it timed out"),
        7 | 8 => (ErrorKind::Unsupported, "it does not support this kind of connection"),
        _ => return Error::other(format!("the proxy did not connect to {host}:{port}: it failed")),
    };
    Error::new(kind, format!("the proxy did not connect to {host}:{port}: {why}"))
}
