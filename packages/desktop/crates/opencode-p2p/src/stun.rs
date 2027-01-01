//! RFC 5389 STUN Binding Request/Response codec and safe local interface discovery.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};

const STUN_BINDING_REQUEST: u16 = 0x0001;
const STUN_BINDING_SUCCESS: u16 = 0x0101;
const STUN_MAGIC_COOKIE: u32 = 0x2112_a442;
const STUN_ATTR_MAPPED_ADDR: u16 = 0x0001;
const STUN_ATTR_XOR_MAPPED_ADDR: u16 = 0x0020;

/// Reflexive IPv4 address reported by a STUN Binding Success response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StunMappedV4 {
    pub ip: Ipv4Addr,
    pub port: u16,
}

/// Parses a `"host:port"` string (handling bracketed IPv6 literals if present).
pub(crate) fn parse_host_port(addr: &str) -> Option<(&str, u16)> {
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

/// Resolves a STUN `"host:port"` to an IPv4 socket address.
pub(crate) fn resolve_stun_v4(addr: &str) -> Option<SocketAddrV4> {
    let (host, port) = parse_host_port(addr)?;
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        return Some(SocketAddrV4::new(v4, port));
    }
    let iter = (host, port).to_socket_addrs().ok()?;
    for sa in iter {
        if let SocketAddr::V4(v4) = sa {
            return Some(v4);
        }
    }
    None
}

/// Builds a 20-byte RFC 5389 STUN Binding Request with the given 12-byte transaction ID.
pub(crate) fn build_binding_request(tx_id: &[u8; 12]) -> [u8; 20] {
    let mut pkt = [0u8; 20];
    pkt[0..2].copy_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    pkt[2..4].copy_from_slice(&0u16.to_be_bytes());
    pkt[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    pkt[8..20].copy_from_slice(tx_id);
    pkt
}

/// Parses an RFC 5389 STUN Binding Success Response matching `expected_tx_id`.
pub(crate) fn parse_binding_response(pkt: &[u8], expected_tx_id: &[u8; 12]) -> Option<StunMappedV4> {
    if pkt.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([pkt[0], pkt[1]]);
    if msg_type != STUN_BINDING_SUCCESS {
        return None;
    }
    let msg_len = usize::from(u16::from_be_bytes([pkt[2], pkt[3]]));
    if 20usize.checked_add(msg_len)? > pkt.len() {
        return None;
    }
    let cookie = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    if cookie != STUN_MAGIC_COOKIE {
        return None;
    }
    if &pkt[8..20] != expected_tx_id {
        return None;
    }

    let mut fallback: Option<StunMappedV4> = None;
    let mut pos = 20usize;
    let end = 20 + msg_len;
    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let attr_len = usize::from(u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]));
        let val = pos + 4;
        if val + attr_len > end {
            break;
        }
        if (attr_type == STUN_ATTR_XOR_MAPPED_ADDR || attr_type == STUN_ATTR_MAPPED_ADDR)
            && attr_len >= 8
            && pkt[val + 1] == 0x01
        {
            let xor = attr_type == STUN_ATTR_XOR_MAPPED_ADDR;
            let raw_port = u16::from_be_bytes([pkt[val + 2], pkt[val + 3]]);
            let raw_ip = u32::from_be_bytes([pkt[val + 4], pkt[val + 5], pkt[val + 6], pkt[val + 7]]);
            let port = if xor { raw_port ^ ((STUN_MAGIC_COOKIE >> 16) as u16) } else { raw_port };
            let ip_be = if xor { raw_ip ^ STUN_MAGIC_COOKIE } else { raw_ip };
            if port > 0 {
                let mapped = StunMappedV4 { ip: Ipv4Addr::from(ip_be), port };
                if xor {
                    return Some(mapped);
                }
                fallback = Some(mapped);
            }
        }
        let padded = (attr_len + 3) & !3;
        pos = val.saturating_add(padded);
    }
    fallback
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

/// Picks the best local IPv4 address matching `remote` (loopback for loopback, primary LAN otherwise).
pub(crate) fn match_local_v4(ifaces: &[Ipv4Addr], remote: Ipv4Addr) -> Ipv4Addr {
    if remote.is_loopback() && ifaces.contains(&Ipv4Addr::LOCALHOST) {
        return Ipv4Addr::LOCALHOST;
    }
    ifaces
        .iter()
        .copied()
        .find(|ip| !ip.is_loopback())
        .or_else(|| ifaces.first().copied())
        .unwrap_or(Ipv4Addr::LOCALHOST)
}

/// Picks the best local IPv6 address matching `remote`.
pub(crate) fn match_local_v6(ifaces: &[Ipv6Addr], remote: Ipv6Addr) -> Ipv6Addr {
    if remote.is_loopback() && ifaces.contains(&Ipv6Addr::LOCALHOST) {
        return Ipv6Addr::LOCALHOST;
    }
    ifaces
        .iter()
        .copied()
        .find(|ip| !ip.is_loopback())
        .or_else(|| ifaces.first().copied())
        .unwrap_or(Ipv6Addr::LOCALHOST)
}
