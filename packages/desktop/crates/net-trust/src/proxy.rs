//! The proxy the app reaches the internet through (Settings › Network), for its own requests and
//! for the processes it spawns.
//!
//! Both routes start in this crate: every native ureq agent is built from the shared base config,
//! which applies [`route`], and the sidecar's environment is built from what [`subprocess`]
//! returns. An unconfigured proxy leaves both alone, which is not the same as refusing one: ureq
//! reads `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY` from the environment on its own,
//! and a spawned process inherits them, so "off" means "whatever the environment already says".
//! The loopback agents that talk to the local server pass `.proxy(None)` after this and keep going
//! direct either way.
//!
//! Only `http://` and `https://` proxies work. `ureq` is built without its `socks-proxy` feature,
//! so a `socks5://` address would parse and then fail to connect; [`check`] refuses one up front.

use std::sync::{OnceLock, PoisonError, RwLock};

/// Why an address can't serve as a proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// A scheme other than `http` or `https`, such as `socks5`, which isn't compiled in.
    Scheme,
    /// No host, a host with a path on it, or a port that isn't a number.
    Address,
}

/// The proxy Settings › Network saved, and the traffic it carries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// `host:port`, optionally with `http://` or `https://` and `user:password@`. Empty for none.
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
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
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
fn normalized(address: &str) -> Option<String> {
    let address = address.trim();
    if address.is_empty() || check(address).is_err() {
        return None;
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

/// The configured proxy as ureq takes it, with the bypass list attached.
#[cfg(not(target_arch = "wasm32"))]
fn configured() -> Option<ureq::Proxy> {
    let live = LIVE.read().unwrap_or_else(PoisonError::into_inner);
    if !live.api {
        return None;
    }
    let parsed = ureq::Proxy::new(&normalized(&live.address)?).ok()?;
    if !matches!(parsed.protocol(), ureq::ProxyProtocol::Http | ureq::ProxyProtocol::Https) {
        return None;
    }
    let bypass: Vec<&str> = live.bypass.split(',').map(str::trim).filter(|host| !host.is_empty()).collect();
    if bypass.is_empty() {
        return Some(parsed);
    }
    // Only the builder takes a bypass list, so the parsed parts go through it again. The
    // credentials survive the round trip verbatim: `Proxy::new` percent-decodes them, `build`
    // percent-encodes them again.
    let mut builder = ureq::Proxy::builder(parsed.protocol()).host(parsed.host()).port(parsed.port());
    if let Some(username) = parsed.username() {
        builder = builder.username(username);
    }
    if let Some(password) = parsed.password() {
        builder = builder.password(password);
    }
    for host in bypass {
        builder = builder.no_proxy(host);
    }
    builder.build().ok()
}
