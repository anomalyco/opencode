//! The certificate check of every HTTPS request and `wss://` socket the app makes: webpki
//! against the union of the roots compiled into the app (Mozilla's, `webpki-root-certs`) and the
//! roots in the operating system's store (`rustls-native-certs`: Windows' ROOT store, macOS'
//! keychain trust settings, the distribution's bundle on Linux).
//!
//! A network that inspects TLS with its own root installed in the system store (a company's)
//! then works, as it does in Desktop's Chromium, where the compiled-in list alone refused it as an
//! unknown issuer. Nothing the compiled-in list accepts is refused (the union contains it), and
//! no revocation is fetched online (as before), so no first connection waits on a revocation
//! server that a network drops.
//!
//! The store is read once per process into a single `Arc<rustls::ClientConfig>` shared by both
//! `ureq` HTTPS connections (via [`build_agent`] / [`connector_for`]) and `tungstenite` WebSockets
//! ([`rustls_client_config`]), dropping the raw OS DER bytes immediately after parsing. Plain
//! `http://` agents built from [`agent_config_for`] never touch the OS certificate store.
//!
//! Every ureq agent starts from [`agent_config`] or [`agent_config_for`]
//! (`scripts/guardrails/net-trust.mjs` fails a `ureq::Agent::config_builder()` or a default agent
//! anywhere else), and a WebSocket's TLS takes [`rustls_client_config`].

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
pub mod sidecar;

#[cfg(not(target_arch = "wasm32"))]
use std::fmt;
#[cfg(not(target_arch = "wasm32"))]
use std::io::{Read, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, OnceLock};

#[cfg(not(target_arch = "wasm32"))]
use ureq::unversioned::transport::Buffers as _;

/// Default per-transport input buffer size (`16 KiB`, vs `ureq 3.5.0`'s `128 KiB` default).
///
/// Holds a full TLS 1.2/1.3 plaintext record (`16,384 B`, RFC 8446 §5.1) in one `read()`, exceeds
/// `LazyBuffers::tmp_and_output`'s `10 KiB` `MIN_TMP_SIZE` without reallocating, and pairs with
/// `.max_response_header_size(DEFAULT_INPUT_BUFFER_SIZE - 1)` (`16,383 B`) so `ureq 3.5.0`'s
/// strict `>` check (`run.rs:583`) reports `Error::LargeResponseHeader` instead of
/// `"Peer disconnected"` when response headers exceed the buffer. Callers talking to arbitrary
/// external origins can call [`with_external_buffers`]. Response bodies and SSE lines stream
/// incrementally through `BodyHandler::do_read`.
#[cfg(not(target_arch = "wasm32"))]
const DEFAULT_INPUT_BUFFER_SIZE: usize = 16 * 1024;

/// Default per-transport output buffer size (`8 KiB`, vs `ureq 3.5.0`'s `128 KiB` default).
///
/// `ureq-proto 0.6.5` streams request headers across multiple flushes (unlimited total header
/// size; each individual request line or `Name: Value\r\n` header line must fit in `8 KiB` or
/// `try_write_prelude` returns `Error::OutputOverflow`) and streams fixed-length and chunked
/// request bodies incrementally in `output_buffer_size` chunks.
#[cfg(not(target_arch = "wasm32"))]
const DEFAULT_OUTPUT_BUFFER_SIZE: usize = 8 * 1024;

/// Response-header cap (`64 KiB`) and single-header output buffer (`32 KiB`) for arbitrary
/// external URLs (CDNs, large CSP/`Set-Cookie` headers, long signed URLs/JWTs).
#[cfg(not(target_arch = "wasm32"))]
const EXTERNAL_MAX_RESPONSE_HEADER_SIZE: usize = 64 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const EXTERNAL_OUTPUT_BUFFER_SIZE: usize = 32 * 1024;

#[cfg(not(target_arch = "wasm32"))]
fn base_config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    ureq::Agent::config_builder()
        .input_buffer_size(DEFAULT_INPUT_BUFFER_SIZE)
        .output_buffer_size(DEFAULT_OUTPUT_BUFFER_SIZE)
        .max_response_header_size(DEFAULT_INPUT_BUFFER_SIZE - 1)
}

/// Widens a config builder's buffers to `64 KiB + 1` input (`64 KiB` max response headers, keeping
/// `Error::LargeResponseHeader` reporting intact) and `32 KiB` output for static or ephemeral
/// fetchers that contact arbitrary external URLs.
#[cfg(not(target_arch = "wasm32"))]
pub fn with_external_buffers(
    config: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>,
) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    config
        .input_buffer_size(EXTERNAL_MAX_RESPONSE_HEADER_SIZE + 1)
        .output_buffer_size(EXTERNAL_OUTPUT_BUFFER_SIZE)
        .max_response_header_size(EXTERNAL_MAX_RESPONSE_HEADER_SIZE)
}

/// A page's requests use the browser's own HTTP stack.
#[cfg(target_arch = "wasm32")]
pub fn with_external_buffers(config: ureq_web::Config) -> ureq_web::Config {
    config
}

/// A ureq agent's configuration that checks certificates against the compiled-in roots and the
/// operating system's via [`build_agent`] or [`connector_for`]; the caller adds its timeouts and
/// the rest. For an agent that may only ever talk to a plain `http://` base, use
/// [`agent_config_for`].
#[cfg(not(target_arch = "wasm32"))]
pub fn agent_config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    base_config().tls_config(tls_config())
}

/// [`agent_config`] for an agent whose requests all go to `base`: a plain `http://` base (the
/// local server) has no TLS, so its configuration reads no certificate store.
#[cfg(not(target_arch = "wasm32"))]
pub fn agent_config_for(base: &str) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    if base.starts_with("http://") { base_config() } else { agent_config() }
}

/// A page's requests: the browser checks their certificates itself.
#[cfg(target_arch = "wasm32")]
pub fn agent_config() -> ureq_web::Config {
    ureq_web::Agent::config_builder()
}

/// A page's requests: the browser checks their certificates itself.
#[cfg(target_arch = "wasm32")]
pub fn agent_config_for(_base: &str) -> ureq_web::Config {
    ureq_web::Agent::config_builder()
}

/// A ureq agent's configuration with the compiled-in roots alone: what every request checked
/// with before this crate. Only the updater's fallback takes it ([`is_certificate_refusal`]): a
/// build whose update check failed where the build before it passed could never fetch the build
/// that repairs it.
#[cfg(not(target_arch = "wasm32"))]
pub fn builtin_agent_config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    with_external_buffers(base_config())
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::WebPki).build())
}

/// A page's requests: the browser checks their certificates itself.
#[cfg(target_arch = "wasm32")]
pub fn builtin_agent_config() -> ureq_web::Config {
    ureq_web::Agent::config_builder()
}

/// Whether a request failed in its TLS handshake (the certificate check refused the server, or
/// the handshake itself failed), rather than on the network or in HTTP.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_certificate_refusal(e: &ureq::Error) -> bool {
    match e {
        ureq::Error::Rustls(_) => true,
        // ureq's rustls transport reports the handshake as the stream's error, the rustls error inside.
        ureq::Error::Io(io) => io.get_ref().is_some_and(|inner| inner.is::<rustls::Error>()),
        _ => false,
    }
}

/// A page's requests have no TLS of their own.
#[cfg(target_arch = "wasm32")]
pub fn is_certificate_refusal(_: &ureq_web::Error) -> bool {
    false
}

/// Builds a `ureq::Agent` that shares the process-wide default connector (and its single
/// deduplicated `Arc<rustls::ClientConfig>`, `rustls::RootCertStore`, and bounded 256-entry TLS
/// session-resumption cache shared with WebSockets) when `config` uses [`tls_config`].
///
/// Each agent still owns its own connection pool and shutdown handle list, so
/// `ureq::Agent::shutdown` only interrupts requests belonging to that agent. Plain `http://`
/// configs from [`agent_config_for`] never touch the OS certificate store.
#[cfg(not(target_arch = "wasm32"))]
pub fn build_agent(config: ureq::config::Config) -> ureq::Agent {
    if matches_shared_tls(config.tls_config()) {
        ureq::Agent::with_parts(
            config,
            AgentConnector(AgentConnectorInner::Shared(shared_connector())),
            ureq::unversioned::resolver::DefaultResolver::default(),
        )
    } else {
        config.into()
    }
}

/// Returns a connector for callers using `ureq::Agent::with_parts` (custom resolvers or transport
/// wrappers). Shares the process-wide default connector whenever `config` uses [`tls_config`]
/// (verified by `matches_shared_tls`), and allocates a private `DefaultConnector` otherwise so
/// custom or plain-`http://` configs cannot poison the shared TLS cache or read the OS store.
#[cfg(not(target_arch = "wasm32"))]
pub fn connector_for(config: &ureq::config::Config) -> AgentConnector {
    if matches_shared_tls(config.tls_config()) {
        AgentConnector(AgentConnectorInner::Shared(shared_connector()))
    } else {
        AgentConnector(AgentConnectorInner::Private(ureq::unversioned::transport::DefaultConnector::default()))
    }
}

/// A page's requests: the browser checks their certificates itself.
#[cfg(target_arch = "wasm32")]
pub fn build_agent(config: ureq_web::Config) -> ureq_web::Agent {
    config.into()
}

/// Private ureq shared-TLS sentinel configuration recognized by [`build_agent`] and
/// [`connector_for`].
///
/// Kept private so external callers cannot pass the zero-cert sentinel (`SHARED_MARKER`) to an
/// unshared `ureq::unversioned::transport::DefaultConnector`.
#[cfg(not(target_arch = "wasm32"))]
fn tls_config() -> ureq::tls::TlsConfig {
    static TLS_CONFIG: OnceLock<ureq::tls::TlsConfig> = OnceLock::new();
    TLS_CONFIG
        .get_or_init(|| ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::Specific(shared_marker())).build())
        .clone()
}

/// The single process-wide rustls client configuration trusting both compiled-in and OS roots,
/// shared by WebSockets (`tungstenite::Connector::Rustls`) and all [`build_agent`] /
/// [`connector_for`] HTTPS connections.
#[cfg(not(target_arch = "wasm32"))]
pub fn rustls_client_config() -> Option<Arc<rustls::ClientConfig>> {
    Some(shared_rustls_config())
}

/// Zero-cert sentinel `Arc` identifying configs produced by [`tls_config`] without retaining raw
/// DER copies of the root certificates in memory.
#[cfg(not(target_arch = "wasm32"))]
static SHARED_MARKER: OnceLock<Arc<Vec<ureq::tls::Certificate<'static>>>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn shared_marker() -> Arc<Vec<ureq::tls::Certificate<'static>>> {
    SHARED_MARKER.get_or_init(|| Arc::new(Vec::new())).clone()
}

/// Single process-wide `rustls::ClientConfig` built once from compiled-in Mozilla roots plus the
/// OS trust store.
#[cfg(not(target_arch = "wasm32"))]
static SHARED_RUSTLS: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();

/// Approximate Rust-heap bytes retained by [`SHARED_RUSTLS`] (`ClientConfig`, `RootCertStore`
/// trust-anchor table, and owned DER anchor buffers); `0` until initialized.
#[cfg(not(target_arch = "wasm32"))]
static SHARED_RUSTLS_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Approximate Rust-heap bytes retained by the process-wide shared TLS root store and
/// `rustls::ClientConfig` (`0` if TLS has not been initialized yet).
#[cfg(not(target_arch = "wasm32"))]
pub fn estimated_bytes() -> usize {
    if SHARED_RUSTLS.get().is_none() {
        return 0;
    }
    SHARED_RUSTLS_BYTES.load(Ordering::Acquire)
}

/// A page's requests use the browser's own TLS stack (`0` Rust-heap bytes).
#[cfg(target_arch = "wasm32")]
pub fn estimated_bytes() -> usize {
    0
}

/// Loads the OS trust store and parses all roots once on a default-stack helper thread (falling
/// back inline only if spawning the helper thread fails; panics inside initialization propagate
/// instead of re-running inline) so smaller-stack worker threads never execute OS CryptoAPI /
/// Security.framework or X.509 parsing on their own stack. Temporary OS DER buffers are dropped
/// immediately after building the store.
#[cfg(not(target_arch = "wasm32"))]
fn shared_rustls_config() -> Arc<rustls::ClientConfig> {
    SHARED_RUSTLS
        .get_or_init(|| {
            match std::thread::Builder::new()
                .name("net-trust-init".into())
                .spawn(build_rustls_client_config)
            {
                Ok(handle) => match handle.join() {
                    Ok(cfg) => cfg,
                    Err(payload) => std::panic::resume_unwind(payload),
                },
                Err(_) => build_rustls_client_config(),
            }
        })
        .clone()
}

#[cfg(not(target_arch = "wasm32"))]
fn build_rustls_client_config() -> Arc<rustls::ClientConfig> {
    let mut store = rustls::RootCertStore::empty();
    let started = std::time::Instant::now();
    let system = rustls_native_certs::load_native_certs().certs;
    let count = system.len();
    let cap = webpki_root_certs::TLS_SERVER_ROOT_CERTS.len() + count;
    let mut seen: std::collections::HashSet<&[u8]> = std::collections::HashSet::with_capacity(cap);
    let mut unique: Vec<rustls::pki_types::CertificateDer<'_>> = Vec::with_capacity(cap);
    for cert in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        let der: &[u8] = cert.as_ref();
        if seen.insert(der) {
            unique.push(rustls::pki_types::CertificateDer::from(der));
        }
    }
    for cert in &system {
        let der: &[u8] = cert.as_ref();
        if seen.insert(der) {
            unique.push(rustls::pki_types::CertificateDer::from(der));
        }
    }
    store.add_parsable_certificates(unique);
    drop(seen);
    drop(system);
    store.roots.shrink_to_fit();
    let store_bytes = root_store_bytes(&store);
    eprintln!(
        "net-trust: read {count} roots from the system store in {} us ({} total unique roots)",
        started.elapsed().as_micros(),
        store.roots.len(),
    );
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
    let config = Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("default TLS protocol versions")
            .with_root_certificates(store)
            .with_no_client_auth(),
    );
    SHARED_RUSTLS_BYTES.store(store_bytes, Ordering::Release);
    config
}

#[cfg(not(target_arch = "wasm32"))]
fn root_store_bytes(store: &rustls::RootCertStore) -> usize {
    let anchors = store
        .roots
        .capacity()
        .saturating_mul(std::mem::size_of::<rustls::pki_types::TrustAnchor<'static>>());
    let der_bytes = store.roots.iter().fold(0usize, |acc, anchor| {
        acc.saturating_add(anchor.subject.len())
            .saturating_add(anchor.subject_public_key_info.len())
            .saturating_add(anchor.name_constraints.as_deref().map_or(0, <[u8]>::len))
    });
    std::mem::size_of::<rustls::ClientConfig>()
        .saturating_add(std::mem::size_of::<rustls::RootCertStore>())
        .saturating_add(anchors)
        .saturating_add(der_bytes)
}

// Enumerates all 6 `ureq::tls::TlsConfig` fields in `ureq 3.5.0` (`provider`, `client_cert`,
// `root_certs`, `use_sni`, `disable_verification`, `rustls_crypto_provider`); re-check on upgrades.
#[cfg(not(target_arch = "wasm32"))]
fn matches_shared_tls(cfg: &ureq::tls::TlsConfig) -> bool {
    let ureq::tls::RootCerts::Specific(certs) = cfg.root_certs() else {
        return false;
    };
    let Some(shared) = SHARED_MARKER.get() else {
        return false;
    };
    cfg.provider() == ureq::tls::TlsProvider::Rustls
        && cfg.client_cert().is_none()
        && cfg.use_sni()
        && !cfg.disable_verification()
        && cfg.unversioned_rustls_crypto_provider().is_none()
        && Arc::ptr_eq(certs, shared)
}

/// Connector produced by [`connector_for`] for custom `ureq::Agent::with_parts` agents.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct AgentConnector(AgentConnectorInner);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
enum AgentConnectorInner {
    Shared(&'static SharedConnector),
    Private(ureq::unversioned::transport::DefaultConnector),
}

#[cfg(not(target_arch = "wasm32"))]
impl ureq::unversioned::transport::Connector<()> for AgentConnector {
    type Out = Box<dyn ureq::unversioned::transport::Transport>;

    fn connect(
        &self,
        details: &ureq::unversioned::transport::ConnectionDetails,
        chained: Option<()>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        match &self.0 {
            AgentConnectorInner::Shared(c) if matches_shared_tls(details.config.tls_config()) => {
                c.connect(details, chained)
            }
            // Defensive fallback if a caller pairs `connector_for(&cfg_a)` with a different `cfg_b`
            // or a request-level TLS override.
            AgentConnectorInner::Shared(_) => {
                ureq::unversioned::transport::DefaultConnector::default().connect(details, chained)
            }
            AgentConnectorInner::Private(c) => c.connect(details, chained),
        }
    }
}

/// Shared `ConnectProxy -> Tcp -> SharedRustls` connector reusing [`SHARED_RUSTLS`] directly
/// instead of building a second `rustls::RootCertStore` inside `ureq::DefaultConnector`.
#[cfg(not(target_arch = "wasm32"))]
struct SharedConnector {
    inner: Box<
        dyn ureq::unversioned::transport::Connector<
                (),
                Out = Box<dyn ureq::unversioned::transport::Transport>,
            >,
    >,
}

#[cfg(not(target_arch = "wasm32"))]
impl fmt::Debug for SharedConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedConnector").finish()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ureq::unversioned::transport::Connector<()> for SharedConnector {
    type Out = Box<dyn ureq::unversioned::transport::Transport>;

    fn connect(
        &self,
        details: &ureq::unversioned::transport::ConnectionDetails,
        chained: Option<()>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        self.inner.connect(details, chained)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct BoxTransportConnector;

#[cfg(not(target_arch = "wasm32"))]
impl<In: ureq::unversioned::transport::Transport> ureq::unversioned::transport::Connector<In>
    for BoxTransportConnector
{
    type Out = Box<dyn ureq::unversioned::transport::Transport>;

    fn connect(
        &self,
        _details: &ureq::unversioned::transport::ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        Ok(chained.map(|t| Box::new(t) as Box<dyn ureq::unversioned::transport::Transport>))
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct SharedRustlsConnector;

#[cfg(not(target_arch = "wasm32"))]
impl<In: ureq::unversioned::transport::Transport> ureq::unversioned::transport::Connector<In>
    for SharedRustlsConnector
{
    type Out = ureq::unversioned::transport::Either<In, SharedRustlsTransport>;

    fn connect(
        &self,
        details: &ureq::unversioned::transport::ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        use ureq::unversioned::transport::{Either, LazyBuffers, TransportAdapter};

        let Some(transport) = chained else {
            return Err(ureq::Error::Tls("SharedRustlsConnector requires a chained transport"));
        };
        if !details.needs_tls() || transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }
        let authority = details
            .uri
            .authority()
            .ok_or(ureq::Error::Tls("Missing URI authority for TLS"))?;
        let host = authority.host();
        let host_bare = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        let name = rustls::pki_types::ServerName::try_from(host_bare)
            .map_err(|_| ureq::Error::Tls("Rustls invalid dns name error"))?
            .to_owned();

        let config = shared_rustls_config();
        let mut conn = rustls::ClientConnection::new(config, name)?;
        let mut sock = TransportAdapter::new(Box::new(transport) as Box<dyn ureq::unversioned::transport::Transport>, details.current_time.clone());
        sock.set_timeout(remaining_connect_timeout(details));
        conn.complete_io(&mut sock)?;
        let stream = rustls::StreamOwned { conn, sock };
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        Ok(Some(Either::B(SharedRustlsTransport { buffers, stream })))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn remaining_connect_timeout(
    details: &ureq::unversioned::transport::ConnectionDetails,
) -> ureq::unversioned::transport::NextTimeout {
    use ureq::unversioned::transport::time::{Duration as UreqDuration, Instant as UreqInstant};

    let mut timeout = details.timeout;
    if let (UreqDuration::Exact(limit), UreqInstant::Exact(now), UreqInstant::Exact(started)) =
        (timeout.after, (details.current_time)(), details.now)
    {
        timeout.after = UreqDuration::Exact(limit.saturating_sub(now.saturating_duration_since(started)));
    }
    timeout
}

#[cfg(not(target_arch = "wasm32"))]
struct SharedRustlsTransport {
    buffers: ureq::unversioned::transport::LazyBuffers,
    stream: rustls::StreamOwned<
        rustls::ClientConnection,
        ureq::unversioned::transport::TransportAdapter,
    >,
}

#[cfg(not(target_arch = "wasm32"))]
impl fmt::Debug for SharedRustlsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedRustlsTransport")
            .field("chained", &self.stream.sock.inner())
            .finish()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ureq::unversioned::transport::Transport for SharedRustlsTransport {
    fn buffers(&mut self) -> &mut dyn ureq::unversioned::transport::Buffers {
        &mut self.buffers
    }

    fn transmit_output(
        &mut self,
        amount: usize,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<(), ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let output = &self.buffers.output()[..amount];
        self.stream.write_all(output)?;
        Ok(())
    }

    fn await_input(
        &mut self,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<bool, ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn shared_connector() -> &'static SharedConnector {
    use ureq::unversioned::transport::{ConnectProxyConnector, Connector, TcpConnector};

    static CONNECTOR: OnceLock<SharedConnector> = OnceLock::new();
    CONNECTOR.get_or_init(|| {
        let chain = ()
            .chain(ConnectProxyConnector::default())
            .chain(TcpConnector::default())
            .chain(SharedRustlsConnector)
            .chain(BoxTransportConnector);
        SharedConnector { inner: Box::new(chain) }
    })
}

/// Error from wrapping a connected [`std::net::TcpStream`] in TLS via [`TlsTcpStream::connect`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub enum TlsConnectError {
    /// Server hostname could not be represented as a valid TLS SNI or IP server name.
    InvalidHost,
    /// TLS configuration or handshake failure (for example, certificate verification refusal).
    Tls(String),
    /// Underlying socket I/O failure during the TLS handshake (timeout, reset, EOF).
    Io(std::io::Error),
}

/// TLS-wrapped [`std::net::TcpStream`] sharing the process-wide [`rustls::ClientConfig`]
/// (compiled-in roots + OS trust store) for non-`ureq` multiplexed streams.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct TlsTcpStream {
    stream: rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>,
}

#[cfg(not(target_arch = "wasm32"))]
impl TlsTcpStream {
    /// Performs the blocking TLS client handshake on `tcp` for `host` within `timeout`, using
    /// the shared process-wide `rustls::ClientConfig` (compiled-in + OS trust store).
    pub fn connect(
        mut tcp: std::net::TcpStream,
        host: &str,
        timeout: std::time::Duration,
    ) -> Result<Self, TlsConnectError> {
        let deadline = std::time::Instant::now() + timeout;
        let host_bare = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        let name = rustls::pki_types::ServerName::try_from(host_bare)
            .map_err(|_| TlsConnectError::InvalidHost)?
            .to_owned();
        let config = shared_rustls_config();
        let mut conn = rustls::ClientConnection::new(config, name)
            .map_err(|err| TlsConnectError::Tls(err.to_string()))?;
        while conn.is_handshaking() {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return Err(TlsConnectError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "TLS handshake timed out",
                )));
            }
            tcp.set_read_timeout(Some(rem)).ok();
            tcp.set_write_timeout(Some(rem)).ok();
            match conn.complete_io(&mut tcp) {
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    if let Some(tls_err) = err
                        .get_ref()
                        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
                    {
                        return Err(TlsConnectError::Tls(tls_err.to_string()));
                    }
                    return Err(TlsConnectError::Io(err));
                }
            }
        }
        Ok(Self { stream: rustls::StreamOwned::new(conn, tcp) })
    }

    /// Underlying TCP socket handle (stable for the lifetime of this stream).
    pub fn tcp(&self) -> &std::net::TcpStream {
        self.stream.get_ref()
    }

    /// True when rustls has encrypted records waiting to flush to the underlying TCP socket.
    pub fn wants_write(&self) -> bool {
        self.stream.conn.wants_write()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Read for TlsTcpStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.stream.read(buf)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Write for TlsTcpStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.stream.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}
