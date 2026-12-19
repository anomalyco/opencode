//! A server URL's socket addresses, and the first one that answers.
//!
//! For the dialers that open their own socket instead of going through a ureq agent: the MCP dialer
//! (`client/mcp/native/dial.rs`) and [`crate::client::Server::reachable`]. A proxied connection
//! resolves the proxy's address here and leaves the server's host name for the proxy to look up
//! (`crates/net-trust/src/proxy.rs`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use rune_core::time::Instant;

/// Resolves an `http(s)` or `ws(s)` URL's authority to deduplicated socket addresses, ordered
/// IPv4-first with dual-stack loopback for exact `localhost` (without rewriting `*.localhost`).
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
