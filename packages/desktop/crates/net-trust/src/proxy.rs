//! The proxy the app reaches the internet through (Settings › Network), for its own requests and
//! for the processes it spawns.
//!
//! Both routes start in this crate: every native ureq agent is built from the shared base config,
//! which applies [`route`], and the sidecar's environment is built from what [`subprocess`]
//! returns. Code that opens its own socket instead of going through an agent asks [`for_url`].
//! An unconfigured proxy leaves all of them alone, which is not the same as refusing one: ureq
//! reads `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY` from the environment on its own,
//! and a spawned process inherits them, so "off" means "whatever the environment already says".
//!
//! `http://`, `https://` and `socks5://` proxies work. SOCKS4 does not: it can only carry an
//! address, never a host name, so every lookup would happen on this computer; [`check`] refuses
//! it, and so does [`configured`] after parsing.
//!
//! # What the proxy is asked to look up
//!
//! Host names are the proxy's to resolve, never this computer's, so a request's destination is
//! not visible to whatever answers DNS here (a provider's resolver, a captive network's, a VPN
//! that has already been left behind). Three things hold that up, and all three are needed:
//!
//! - ureq skips its resolver entirely for a proxied request and hands the host name to the proxy
//!   (`run.rs`: `addrs = resolver.empty()` unless the proxy wants a local lookup).
//! - A proxy built here always sets `resolve_target(false)`, because ureq's own default is `true`
//!   for `socks4://` and bare `socks5://`. An address typed as `socks5://` is rewritten to
//!   `socks5h://` for the same reason ([`normalized`]): same wire protocol, remote lookup.
//! - The dialers that open their own socket ([`for_url`]) resolve the proxy's address and no
//!   other.
//!
//! What stays outside this: the browser panes (CEF follows the operating system's proxy, not this
//! one), plugin-opened WebSockets, and any program the sidecar starts that ignores the proxy
//! environment variables.

use std::sync::{OnceLock, PoisonError, RwLock};

/// Why an address can't serve as a proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// A scheme other than `http`, `https` or `socks5`.
    Scheme,
    /// SOCKS4, which has no way to carry a host name: every lookup would happen on this computer.
    Socks4,
    /// No host, a host with a path on it, or a port that isn't a number.
    Address,
}

/// The schemes an address may carry. `socks` and `socks5` are rewritten to `socks5h` so the proxy
/// does the looking up ([`normalized`]).
const SCHEMES: &[&str] = &["http", "https", "socks", "socks5", "socks5h"];

/// Hosts that never go through the proxy, whatever the bypass list says: the local server and the
/// rest of this machine, matching what the processes the app spawns are told
/// (`apply_loopback_no_proxy`). `::1` appears bracketed as well because that is how ureq hands a
/// URL's host over.
const LOOPBACK: &[&str] = &["127.0.0.1", "localhost", ".localhost", "::1", "[::1]"];

/// The proxy Settings › Network saved, and the traffic it carries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// `host:port`, optionally with `http://`, `https://` or `socks5://` and `user:password@`.
    /// Empty for none.
    pub address: String,
    /// The hosts that keep going direct, comma-separated (`example.com`, `.example.com`), as
    /// `NO_PROXY` has them.
    pub bypass: String,
    /// The app's own HTTP and HTTPS requests go through it.
    pub api: bool,
    /// The processes the app spawns go through it, the local server among them.
    pub subprocess: bool,
}

/// No proxy configured: what a build starts on until Settings loads.
const NONE: Config = Config { address: String::new(), bypass: String::new(), api: false, subprocess: false };

/// The proxy in force, replaced whole whenever Settings › Network saves.
static LIVE: RwLock<Config> = RwLock::new(NONE);

/// The proxy this process launched with, which is the one its existing agents and its running
/// sidecar are actually on.
static LAUNCH: OnceLock<Config> = OnceLock::new();

/// Checks an address a person typed, so the page can say why it won't be used instead of leaving
/// requests to fail later.
pub fn check(address: &str) -> Result<(), Problem> {
    let address = address.trim();
    let (scheme, rest) = address.split_once("://").unwrap_or(("http", address));
    if scheme.eq_ignore_ascii_case("socks4") || scheme.eq_ignore_ascii_case("socks4a") {
        return Err(Problem::Socks4);
    }
    if !SCHEMES.iter().any(|known| scheme.eq_ignore_ascii_case(known)) {
        return Err(Problem::Scheme);
    }
    // A password may hold an `@` of its own, so the host is whatever follows the last one.
    let authority = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    // An IPv6 literal keeps its own colons inside brackets (`[::1]:8080`).
    let host_end = authority.rfind(']').map_or(0, |bracket| bracket + 1);
    let (host, port) = match authority[host_end..].split_once(':') {
        Some((head, port)) => (&authority[..host_end + head.len()], Some(port)),
        None => (authority, None),
    };
    if host.is_empty() || host.contains('/') {
        return Err(Problem::Address);
    }
    if let Some(port) = port
        && port.parse::<u16>().is_err()
    {
        return Err(Problem::Address);
    }
    Ok(())
}

/// Puts `config` in force: agents built and processes spawned from here on take it.
///
/// Agents already built and processes already running keep the route they started with, so the
/// first call is what this process is really on and [`changed_since_launch`] reports the rest.
pub fn configure(config: Config) {
    LAUNCH.get_or_init(|| config.clone());
    let mut live = LIVE.write().unwrap_or_else(PoisonError::into_inner);
    *live = config;
}

/// Whether the saved proxy differs from the one this process launched with, leaving its agents and
/// its running sidecar on the old route until the app restarts.
pub fn changed_since_launch() -> bool {
    let live = LIVE.read().unwrap_or_else(PoisonError::into_inner);
    LAUNCH.get().is_some_and(|launch| *launch != *live)
}

/// The proxy the processes the app spawns inherit, as the address and the hosts that bypass it;
/// `None` leaves the environment they inherit untouched.
pub fn subprocess() -> Option<(String, String)> {
    let live = LIVE.read().unwrap_or_else(PoisonError::into_inner);
    if !live.subprocess {
        return None;
    }
    Some((normalized(&live.address)?, live.bypass.clone()))
}

/// The address as ureq and a spawned process both want it, with the scheme [`check`] lets a person
/// leave off. `None` when there is nothing usable to route through.
///
/// Settings › Network shows this back whenever it differs from what was typed, because both
/// rewrites change what happens: the scheme decides the protocol, and `socks5h` is what keeps host
/// names off this computer.
pub fn normalized(address: &str) -> Option<String> {
    let address = address.trim();
    if address.is_empty() || check(address).is_err() {
        return None;
    }
    let (scheme, rest) = address.split_once("://").unwrap_or(("http", address));
    // `socks5` has the host name looked up here and sends on the address it finds; `socks5h` sends
    // the name and lets the proxy look it up. Same wire protocol, and only the second keeps the
    // lookup off this computer, so either spelling becomes the second.
    if scheme.eq_ignore_ascii_case("socks") || scheme.eq_ignore_ascii_case("socks5") {
        return Some(format!("socks5h://{rest}"));
    }
    if address.contains("://") {
        return Some(address.to_owned());
    }
    Some(format!("http://{address}"))
}

/// Routes a shared agent config through the configured proxy, or leaves ureq's own reading of the
/// environment in place when the app's own requests aren't proxied.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn route(
    config: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>,
) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    match configured() {
        Some(proxy) => config.proxy(Some(proxy)),
        None => config,
    }
}

/// The proxy `url` goes through, for the dialers that open their own socket instead of going
/// through a ureq agent: the configured proxy unless its bypass list names the host, and otherwise
/// whatever the environment names, which is what an agent falls back to. `None` means direct.
///
/// A `url` that doesn't parse keeps the proxy rather than going around it.
#[cfg(not(target_arch = "wasm32"))]
pub fn for_url(url: &str) -> Option<ureq::Proxy> {
    let proxy = match configured() {
        Some(proxy) => proxy,
        None => ureq::Proxy::try_from_env()?,
    };
    let bypassed = url.parse::<ureq::http::Uri>().is_ok_and(|uri| proxy.is_no_proxy(&uri));
    (!bypassed).then_some(proxy)
}

/// The configured proxy as ureq takes it, with host names left for the proxy to look up and the
/// bypass list attached. `None` when the app's own requests aren't proxied.
#[cfg(not(target_arch = "wasm32"))]
pub fn configured() -> Option<ureq::Proxy> {
    let live = LIVE.read().unwrap_or_else(PoisonError::into_inner);
    if !live.api {
        return None;
    }
    let parsed = ureq::Proxy::new(&normalized(&live.address)?).ok()?;
    // `check` refuses the rest already; SOCKS4 is refused twice over because it would move every
    // lookup back onto this computer.
    if !matches!(
        parsed.protocol(),
        ureq::ProxyProtocol::Http
            | ureq::ProxyProtocol::Https
            | ureq::ProxyProtocol::Socks5
            | ureq::ProxyProtocol::Socks5h
    ) {
        return None;
    }
    // Always built again through the builder, never returned as parsed: only the builder takes
    // `resolve_target` and a bypass list, and both carry the page's promises. The credentials
    // survive the round trip verbatim: `Proxy::new` percent-decodes them, `build` re-encodes them.
    let mut builder = ureq::Proxy::builder(parsed.protocol())
        .host(parsed.host())
        .port(parsed.port())
        .resolve_target(false);
    if let Some(username) = parsed.username() {
        builder = builder.username(username);
    }
    if let Some(password) = parsed.password() {
        builder = builder.password(password);
    }
    for host in LOOPBACK
        .iter()
        .copied()
        .chain(live.bypass.split(',').map(str::trim))
        .filter(|host| !host.is_empty())
    {
        builder = builder.no_proxy(host);
    }
    builder.build().ok()
}
