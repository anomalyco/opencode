//! Dual-stack name resolver wrapping [`ureq::unversioned::resolver::DefaultResolver`].
//!
//! On Windows, `getaddrinfo("localhost")` returns `::1` ahead of `127.0.0.1` and Winsock retries
//! a refused `SYN` for ~2.1 s before reporting `WSAECONNREFUSED`. Exact `localhost` resolves
//! directly to `127.0.0.1` then `::1` (honoring `IpFamily`), and any other loopback-resolving
//! addresses prefer IPv4 ahead of IPv6. Non-loopback dual-stack addresses preserve the OS's
//! preferred first family and interleave families (`primary[0], secondary[0], primary[1], ...`)
//! so a run of unreachable addresses in one family cannot exhaust a tight dial deadline before
//! the other family is tried.

#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use ureq::config::{Config, IpFamily};
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

/// Orders resolved socket addresses with deduplication:
/// - Loopback addresses (`addr.ip().is_loopback()`) come first with IPv4 ahead of IPv6.
/// - Non-loopback addresses keep the OS's preferred first family and interleave families while
///   preserving relative order within each family.
pub fn order_socket_addrs(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut loop_v4 = Vec::new();
    let mut loop_v6 = Vec::new();
    let mut primary = Vec::new();
    let mut secondary = Vec::new();
    let mut first_remote_v4: Option<bool> = None;

    for addr in addrs {
        let bucket = if addr.ip().is_loopback() {
            if addr.is_ipv4() {
                &mut loop_v4
            } else {
                &mut loop_v6
            }
        } else {
            let first_v4 = *first_remote_v4.get_or_insert_with(|| addr.is_ipv4());
            if addr.is_ipv4() == first_v4 {
                &mut primary
            } else {
                &mut secondary
            }
        };
        if !bucket.contains(&addr) {
            bucket.push(addr);
        }
    }

    let mut out =
        Vec::with_capacity(loop_v4.len() + loop_v6.len() + primary.len() + secondary.len());
    out.extend(loop_v4);
    out.extend(loop_v6);
    let (mut a, mut b) = (primary.into_iter(), secondary.into_iter());
    loop {
        match (a.next(), b.next()) {
            (Some(x), Some(y)) => {
                out.push(x);
                out.push(y);
            }
            (Some(x), None) => out.push(x),
            (None, Some(y)) => out.push(y),
            (None, None) => break,
        }
    }
    out
}

#[derive(Debug, Default)]
pub(crate) struct DualStackResolver(DefaultResolver);

impl Resolver for DualStackResolver {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        if let Some(scheme) = uri.scheme()
            && let Some(authority) = uri.authority()
            && authority.host().eq_ignore_ascii_case("localhost")
            && let Some(port) = authority.port_u16().or_else(|| {
                let s = scheme.as_str();
                if s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("ws") {
                    Some(80)
                } else if s.eq_ignore_ascii_case("https") || s.eq_ignore_ascii_case("wss") {
                    Some(443)
                } else {
                    None
                }
            })
        {
            let mut out = self.empty();
            let v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
            let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port);
            match config.ip_family() {
                IpFamily::Any => {
                    out.push(v4);
                    out.push(v6);
                }
                IpFamily::Ipv4Only => out.push(v4),
                IpFamily::Ipv6Only => out.push(v6),
            }
            return Ok(out);
        }

        let resolved = self.0.resolve(uri, config, timeout)?;
        if resolved.len() <= 1 {
            return Ok(resolved);
        }
        let mut out = self.empty();
        for addr in order_socket_addrs(resolved.iter().copied()) {
            out.push(addr);
        }
        Ok(out)
    }
}
