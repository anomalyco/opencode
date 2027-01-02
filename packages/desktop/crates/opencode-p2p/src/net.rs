//! STUN server DNS resolution and safe local interface IP discovery.
//!
//! STUN packet encoding, decoding, probing, and refresh live inside `libblood_p2p` (`bp_ep_*`).

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};

fn parse_host_port(addr: &str) -> Option<(&str, u16)> {
    let trimmed = addr.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail.strip_prefix(':')?.parse::<u16>().ok()?;
        return (port > 0 && !host.is_empty()).then_some((host, port));
    }
    let (host, port_str) = trimmed.rsplit_once(':')?;
    let port = port_str.parse::<u16>().ok()?;
    (port > 0 && !host.is_empty()).then_some((host, port))
}

/// Resolves a STUN `"host:port"` to a usable IPv4 socket address.
pub(crate) fn resolve_stun_v4(addr: &str) -> Option<SocketAddrV4> {
    let (host, port) = parse_host_port(addr)?;
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        return (!v4.is_unspecified() && !v4.is_multicast()).then(|| SocketAddrV4::new(v4, port));
    }
    let iter = (host, port).to_socket_addrs().ok()?;
    for sa in iter {
        if let SocketAddr::V4(v4) = sa
            && !v4.ip().is_unspecified()
            && !v4.ip().is_multicast()
        {
            return Some(v4);
        }
    }
    None
}

/// Discovers usable local IPv4 addresses (active outbound LAN IP via kernel route lookup +
/// loopback `127.0.0.1`) without sending packets or using platform `unsafe` syscalls.
pub(crate) fn discover_local_v4() -> Vec<Ipv4Addr> {
    let mut out = Vec::with_capacity(4);
    for probe in ["1.1.1.1:80", "10.255.255.254:80", "192.168.0.1:80"] {
        if let Ok(sock) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            && sock.connect(probe).is_ok()
            && let Ok(SocketAddr::V4(local)) = sock.local_addr()
        {
            let ip = *local.ip();
            if !ip.is_unspecified() && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    if !out.contains(&Ipv4Addr::LOCALHOST) {
        out.push(Ipv4Addr::LOCALHOST);
    }
    out
}

/// Discovers usable local IPv6 addresses (active outbound global/ULA IPv6 via kernel route lookup +
/// loopback `::1`).
pub(crate) fn discover_local_v6() -> Vec<Ipv6Addr> {
    let mut out = Vec::with_capacity(2);
    if let Ok(sock) = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))
        && sock.connect("[2606:4700:4700::1111]:80").is_ok()
        && let Ok(SocketAddr::V6(local)) = sock.local_addr()
    {
        let ip = *local.ip();
        if !ip.is_unspecified() && !ip.is_unicast_link_local() && !out.contains(&ip) {
            out.push(ip);
        }
    }
    if !out.contains(&Ipv6Addr::LOCALHOST) {
        out.push(Ipv6Addr::LOCALHOST);
    }
    out
}