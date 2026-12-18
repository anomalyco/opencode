//! IPv4-first name resolver wrapping [`ureq::unversioned::resolver::DefaultResolver`].
//!
//! On Windows, `getaddrinfo("localhost")` returns `::1` ahead of `127.0.0.1` and Winsock retries
//! a refused `SYN` for ~2.1 s before reporting `WSAECONNREFUSED`. Resolving exact `localhost`
//! directly to `127.0.0.1` then `::1` and ordering IPv4 ahead of IPv6 for other dual-stack
//! hosts (preserving OS order within each family, `IpFamily` filtering, and IPv6 fallback)
//! matches `opencode-kit`'s direct TCP dialers and avoids 2.1 s stalls on cold connections to
//! IPv4-bound loopback or dual-stack servers.

#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use ureq::config::{Config, IpFamily};
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

#[derive(Debug, Default)]
pub(crate) struct Ipv4FirstResolver(DefaultResolver);

impl Resolver for Ipv4FirstResolver {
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
        for addr in resolved.iter().copied() {
            if addr.is_ipv4() && !out.iter().any(|a| *a == addr) {
                out.push(addr);
            }
        }
        for addr in resolved.iter().copied() {
            if addr.is_ipv6() && !out.iter().any(|a| *a == addr) {
                out.push(addr);
            }
        }
        Ok(out)
    }
}
