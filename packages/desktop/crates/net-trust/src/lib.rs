//! The certificate check of every HTTPS request and `wss://` socket the app makes: webpki
//! against the union of the roots compiled into the app (Mozilla's, `webpki-roots`) and the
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

mod body;
pub use body::{
    BodyReadError, DEFAULT_BODY_LIMIT, read_body_bytes_limited, read_body_string_limited,
    read_body_string_lossy_limited,
};

pub mod proxy;

#[cfg(not(target_arch = "wasm32"))]
mod resolver;
#[cfg(not(target_arch = "wasm32"))]
pub use resolver::order_socket_addrs;
#[cfg(not(target_arch = "wasm32"))]
pub mod sidecar;

#[cfg(target_arch = "wasm32")]
mod wasm {
    /// A page's requests use the browser's own HTTP stack.
    pub fn with_external_buffers(config: ureq_web::Config) -> ureq_web::Config { config }
    /// A page's requests: the browser checks their certificates itself.
    pub fn agent_config() -> ureq_web::Config { ureq_web::Agent::config_builder() }
    /// A page's requests: the browser checks their certificates itself.
    pub fn agent_config_for(_base: &str) -> ureq_web::Config { ureq_web::Agent::config_builder() }
    /// A page's requests: the browser checks their certificates itself.
    pub fn builtin_agent_config() -> ureq_web::Config { ureq_web::Agent::config_builder() }
    /// A page's requests have no TLS of their own.
    pub fn is_certificate_refusal(_: &ureq_web::Error) -> bool { false }
    /// A page's requests: the browser checks their certificates itself.
    pub fn build_agent(config: ureq_web::Config) -> ureq_web::Agent { config.into() }
    /// A page's requests use the browser's own TLS stack (`0` Rust-heap bytes).
    pub fn estimated_bytes() -> usize { 0 }
    /// A page's requests use the browser's own TLS stack (`0` Rust-heap bytes).
    pub fn estimated_pool_bytes() -> usize { 0 }
}

#[cfg(target_arch = "wasm32")]
pub use wasm::{
    agent_config, agent_config_for, build_agent, builtin_agent_config, estimated_bytes,
    estimated_pool_bytes, is_certificate_refusal, with_external_buffers,
};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::fmt;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};

    use ureq::unversioned::transport::Buffers as _;

    /// Default per-transport input buffer size (`16 KiB`, vs `ureq 3.5.0`'s `128 KiB` default).
    const DEFAULT_INPUT_BUFFER_SIZE: usize = 16 * 1024;
    /// Default per-transport output buffer size (`8 KiB`, vs `ureq 3.5.0`'s `128 KiB` default).
    const DEFAULT_OUTPUT_BUFFER_SIZE: usize = 8 * 1024;
    /// Default idle connection pool caps (vs `ureq`'s `10` total / `3` per host), bounding
    /// pooled `~60 KiB` rustls transports across multi-server and external agents without hurting
    /// active request throughput.
    const DEFAULT_MAX_IDLE_CONNECTIONS: usize = 4;
    const DEFAULT_MAX_IDLE_CONNECTIONS_PER_HOST: usize = 2;
    /// Response-header cap (`64 KiB`) and single-header output buffer (`32 KiB`) for external URLs.
    const EXTERNAL_MAX_RESPONSE_HEADER_SIZE: usize = 64 * 1024;
    const EXTERNAL_OUTPUT_BUFFER_SIZE: usize = 32 * 1024;

    /// Conservative per-connection heap estimate for `rustls::ClientConnection` internal TLS record
    /// deframer, plaintext/send queues, and cipher state (`~36 KiB` per live/pooled TLS stream).
    const RUSTLS_CONN_ESTIMATE_BYTES: usize = 36 * 1024;

    fn base_config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
        crate::proxy::route(ureq::Agent::config_builder())
            .input_buffer_size(DEFAULT_INPUT_BUFFER_SIZE)
            .output_buffer_size(DEFAULT_OUTPUT_BUFFER_SIZE)
            .max_response_header_size(DEFAULT_INPUT_BUFFER_SIZE - 1)
            .max_idle_connections(DEFAULT_MAX_IDLE_CONNECTIONS)
            .max_idle_connections_per_host(DEFAULT_MAX_IDLE_CONNECTIONS_PER_HOST)
            .middleware(crate::body::GzipMiddleware)
    }

    /// Widens a config builder's buffers to `64 KiB + 1` input (`64 KiB` max response headers,
    /// keeping `Error::LargeResponseHeader` reporting intact) and `32 KiB` output for static or
    /// ephemeral fetchers that contact arbitrary external URLs.
    pub fn with_external_buffers(
        config: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>,
    ) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
        config
            .input_buffer_size(EXTERNAL_MAX_RESPONSE_HEADER_SIZE + 1)
            .output_buffer_size(EXTERNAL_OUTPUT_BUFFER_SIZE)
            .max_response_header_size(EXTERNAL_MAX_RESPONSE_HEADER_SIZE)
    }

    /// A ureq agent's configuration that checks certificates against the compiled-in roots and the
    /// operating system's via [`build_agent`] or [`connector_for`]; the caller adds its timeouts
    /// and the rest. For an agent that may only ever talk to a plain `http://` base, use
    /// [`agent_config_for`].
    pub fn agent_config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
        base_config().tls_config(tls_config())
    }

    /// [`agent_config`] for an agent whose requests all go to `base`: a plain `http://` base (the
    /// local server) has no TLS, so its configuration reads no certificate store.
    pub fn agent_config_for(
        base: &str,
    ) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
        if base.as_bytes().get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"http://")) {
            base_config()
        } else {
            agent_config()
        }
    }

    /// A ureq agent's configuration with the compiled-in roots alone: what every request checked
    /// with before this crate. Only the updater's fallback takes it ([`is_certificate_refusal`]):
    /// shares a single process-wide WebPKI `Arc<rustls::ClientConfig>` via [`build_agent`] /
    /// [`connector_for`].
    pub fn builtin_agent_config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
        with_external_buffers(base_config()).tls_config(builtin_tls_config())
    }

    /// Whether a request failed in its TLS handshake (the certificate check refused the server, or
    /// the handshake itself failed), rather than on the network or in HTTP.
    pub fn is_certificate_refusal(e: &ureq::Error) -> bool {
        match e {
            ureq::Error::Rustls(_) => true,
            ureq::Error::Io(io) => io.get_ref().is_some_and(|inner| inner.is::<rustls::Error>()),
            _ => false,
        }
    }

    /// Builds a `ureq::Agent` that shares the process-wide default connector (and its single
    /// deduplicated `Arc<rustls::ClientConfig>`, `rustls::RootCertStore`, and bounded 256-entry
    /// TLS session-resumption cache shared with WebSockets) when `config` uses [`tls_config`] or
    /// [`builtin_tls_config`].
    ///
    /// Each agent still owns its own connection pool and shutdown handle list, so
    /// `ureq::Agent::shutdown` only interrupts requests belonging to that agent. Plain `http://`
    /// configs from [`agent_config_for`] never touch the OS certificate store.
    pub fn build_agent(config: ureq::config::Config) -> ureq::Agent {
        let tls = config.tls_config();
        let resolver = crate::resolver::DualStackResolver::default();
        if matches_shared_tls(tls) {
            ureq::Agent::with_parts(
                config,
                AgentConnector(AgentConnectorInner::Shared(shared_connector())),
                resolver,
            )
        } else if matches_builtin_tls(tls) {
            ureq::Agent::with_parts(
                config,
                AgentConnector(AgentConnectorInner::Shared(shared_builtin_connector())),
                resolver,
            )
        } else {
            ureq::Agent::with_parts(
                config,
                ureq::unversioned::transport::DefaultConnector::default(),
                resolver,
            )
        }
    }

    /// Returns a connector for callers using `ureq::Agent::with_parts` (custom resolvers or
    /// transport wrappers). Shares the process-wide default connector whenever `config` uses
    /// [`tls_config`] or [`builtin_tls_config`], and allocates a private `DefaultConnector`
    /// otherwise so custom or plain-`http://` configs cannot poison the shared TLS cache or read
    /// the OS store.
    pub fn connector_for(config: &ureq::config::Config) -> AgentConnector {
        let tls = config.tls_config();
        if matches_shared_tls(tls) {
            AgentConnector(AgentConnectorInner::Shared(shared_connector()))
        } else if matches_builtin_tls(tls) {
            AgentConnector(AgentConnectorInner::Shared(shared_builtin_connector()))
        } else {
            AgentConnector(AgentConnectorInner::Private(
                ureq::unversioned::transport::DefaultConnector::default(),
            ))
        }
    }

    fn tls_config() -> ureq::tls::TlsConfig {
        static TLS_CONFIG: OnceLock<ureq::tls::TlsConfig> = OnceLock::new();
        TLS_CONFIG
            .get_or_init(|| {
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::Specific(shared_marker()))
                    .build()
            })
            .clone()
    }

    fn builtin_tls_config() -> ureq::tls::TlsConfig {
        static BUILTIN_TLS_CONFIG: OnceLock<ureq::tls::TlsConfig> = OnceLock::new();
        BUILTIN_TLS_CONFIG
            .get_or_init(|| {
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::Specific(builtin_marker()))
                    .build()
            })
            .clone()
    }

    /// The single process-wide rustls client configuration trusting both compiled-in and OS roots,
    /// shared by WebSockets (`tungstenite::Connector::Rustls`) and all [`build_agent`] /
    /// [`connector_for`] HTTPS connections.
    pub fn rustls_client_config() -> Option<Arc<rustls::ClientConfig>> {
        Some(shared_rustls_config())
    }

    static SHARED_MARKER: OnceLock<Arc<Vec<ureq::tls::Certificate<'static>>>> = OnceLock::new();
    static BUILTIN_MARKER: OnceLock<Arc<Vec<ureq::tls::Certificate<'static>>>> = OnceLock::new();

    fn shared_marker() -> Arc<Vec<ureq::tls::Certificate<'static>>> {
        SHARED_MARKER.get_or_init(|| Arc::new(Vec::new())).clone()
    }

    fn builtin_marker() -> Arc<Vec<ureq::tls::Certificate<'static>>> {
        BUILTIN_MARKER.get_or_init(|| Arc::new(Vec::new())).clone()
    }

    static SHARED_RUSTLS: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    static BUILTIN_RUSTLS: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    static SHARED_RUSTLS_BYTES: AtomicUsize = AtomicUsize::new(0);
    static BUILTIN_RUSTLS_BYTES: AtomicUsize = AtomicUsize::new(0);
    static LIVE_POOL_BYTES: AtomicUsize = AtomicUsize::new(0);

    /// Approximate Rust-heap bytes retained by the process-wide shared TLS root stores and
    /// `rustls::ClientConfig`s (`0` if TLS has not been initialized yet).
    pub fn estimated_bytes() -> usize {
        let shared =
            if SHARED_RUSTLS.get().is_some() { SHARED_RUSTLS_BYTES.load(Ordering::Acquire) } else { 0 };
        let builtin =
            if BUILTIN_RUSTLS.get().is_some() { BUILTIN_RUSTLS_BYTES.load(Ordering::Acquire) } else { 0 };
        shared.saturating_add(builtin)
    }

    /// Approximate Rust-heap bytes retained by live/pooled `SharedRustlsTransport` and
    /// `TlsTcpStream` buffers and `rustls::ClientConnection` record buffers (incremented on live
    /// transport/buffer allocation and decremented on `Drop`). Strictly disjoint from
    /// [`estimated_bytes`].
    pub fn estimated_pool_bytes() -> usize {
        LIVE_POOL_BYTES.load(Ordering::Relaxed)
    }

    /// Loads the OS trust store and parses all roots once on a default-stack helper thread so
    /// smaller-stack worker threads never execute OS CryptoAPI / Security.framework or X.509
    /// parsing on their own stack. Temporary OS DER buffers are dropped immediately after parsing.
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

    fn builtin_rustls_config() -> Arc<rustls::ClientConfig> {
        BUILTIN_RUSTLS
            .get_or_init(|| {
                // Construct directly from `webpki_roots::TLS_SERVER_ROOTS` (matching ureq's
                // `RootCerts::WebPki`) so externally supplied name constraints stay intact.
                let mut store = rustls::RootCertStore {
                    roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
                };
                store.roots.shrink_to_fit();
                let store_bytes = root_store_bytes(&store, store.roots.len());
                let config = finish_client_config(store);
                BUILTIN_RUSTLS_BYTES.store(store_bytes, Ordering::Release);
                config
            })
            .clone()
    }

    fn finish_client_config(store: rustls::RootCertStore) -> Arc<rustls::ClientConfig> {
        let provider = rustls::crypto::CryptoProvider::get_default()
            .cloned()
            .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
        Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("default TLS protocol versions")
                .with_root_certificates(store)
                .with_no_client_auth(),
        )
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn build_rustls_client_config() -> Arc<rustls::ClientConfig> {
        let started = std::time::Instant::now();
        let system = rustls_native_certs::load_native_certs().certs;
        let count = system.len();

        // Deduplicate raw OS DER bytes before X.509 parsing so duplicate system entries are only
        // parsed once, then drop the raw OS DER buffers immediately.
        let mut seen_der: std::collections::HashSet<&[u8]> =
            std::collections::HashSet::with_capacity(count);
        let mut unique_der: Vec<rustls::pki_types::CertificateDer<'_>> = Vec::with_capacity(count);
        for cert in &system {
            let der: &[u8] = cert.as_ref();
            if seen_der.insert(der) {
                unique_der.push(rustls::pki_types::CertificateDer::from(der));
            }
        }
        let mut os_store = rustls::RootCertStore::empty();
        os_store.add_parsable_certificates(unique_der);
        drop(seen_der);
        drop(system);

        // Seed directly from `webpki_roots::TLS_SERVER_ROOTS` ('static pre-parsed anchors — zero
        // heap allocation for Mozilla's roots, keeping externally supplied name constraints).
        // Deduplicate OS anchors by `(subject, subject_public_key_info, name_constraints)` so
        // corporate anchors sharing `(subject, spki)` with distinct constraints are never dropped
        // order-dependently, while skipping unconstrained OS copies of Mozilla-constrained roots
        // so Mozilla's explicit restrictions stay intact.
        let mut seen_anchors: std::collections::HashSet<(&[u8], &[u8], Option<&[u8]>)> =
            std::collections::HashSet::with_capacity(
                webpki_roots::TLS_SERVER_ROOTS.len() + os_store.roots.len(),
            );
        let mut mozilla_constrained: std::collections::HashSet<(&[u8], &[u8])> =
            std::collections::HashSet::new();
        for anchor in webpki_roots::TLS_SERVER_ROOTS {
            let subject = anchor.subject.as_ref();
            let spki = anchor.subject_public_key_info.as_ref();
            let constraints = anchor.name_constraints.as_deref();
            if constraints.is_some() {
                mozilla_constrained.insert((subject, spki));
            }
            seen_anchors.insert((subject, spki, constraints));
        }
        let mut extra = 0usize;
        let mut keep = Vec::with_capacity(os_store.roots.len());
        for anchor in &os_store.roots {
            let subject = anchor.subject.as_ref();
            let spki = anchor.subject_public_key_info.as_ref();
            let constraints = anchor.name_constraints.as_deref();
            let shadowed_by_mozilla_constraint =
                constraints.is_none() && mozilla_constrained.contains(&(subject, spki));
            let is_new = !shadowed_by_mozilla_constraint
                && seen_anchors.insert((subject, spki, constraints));
            if is_new {
                extra += 1;
            }
            keep.push(is_new);
        }
        drop(seen_anchors);
        drop(mozilla_constrained);

        let borrowed_prefix = webpki_roots::TLS_SERVER_ROOTS.len();
        let mut store = rustls::RootCertStore {
            roots: Vec::with_capacity(borrowed_prefix + extra),
        };
        store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        for (anchor, keep_anchor) in os_store.roots.into_iter().zip(keep) {
            if keep_anchor {
                store.roots.push(anchor);
            }
        }
        store.roots.shrink_to_fit();
        let store_bytes = root_store_bytes(&store, borrowed_prefix);
        std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!(
                "net-trust: read {count} roots from the system store in {} us ({} total unique roots)\n",
                started.elapsed().as_micros(),
                store.roots.len(),
            ),
        )
        .ok();
        let config = finish_client_config(store);
        SHARED_RUSTLS_BYTES.store(store_bytes, Ordering::Release);
        config
    }

    /// Approximate Rust-heap bytes retained by `store` and its `ClientConfig`: skips the
    /// `borrowed_prefix` of `'static` `webpki_roots::TLS_SERVER_ROOTS` anchors whose DER bytes
    /// live in `.rodata`, counting only the `Vec` backing and owned OS anchor DER allocations.
    fn root_store_bytes(store: &rustls::RootCertStore, borrowed_prefix: usize) -> usize {
        let anchors = store
            .roots
            .capacity()
            .saturating_mul(std::mem::size_of::<rustls::pki_types::TrustAnchor<'static>>());
        let der_bytes = store
            .roots
            .get(borrowed_prefix..)
            .unwrap_or(&[])
            .iter()
            .fold(0usize, |acc, anchor| {
                acc.saturating_add(anchor.subject.len())
                    .saturating_add(anchor.subject_public_key_info.len())
                    .saturating_add(anchor.name_constraints.as_deref().map_or(0, <[u8]>::len))
            });
        std::mem::size_of::<rustls::ClientConfig>()
            .saturating_add(std::mem::size_of::<rustls::RootCertStore>())
            .saturating_add(anchors)
            .saturating_add(der_bytes)
    }

    // Enumerates all 6 `ureq::tls::TlsConfig` fields in `ureq 3.5+` (`provider`, `client_cert`,
    // `root_certs`, `use_sni`, `disable_verification`, `rustls_crypto_provider`); re-check on upgrades.
    fn matches_marker_tls(
        cfg: &ureq::tls::TlsConfig,
        marker: &OnceLock<Arc<Vec<ureq::tls::Certificate<'static>>>>,
    ) -> bool {
        let ureq::tls::RootCerts::Specific(certs) = cfg.root_certs() else { return false };
        let Some(expected) = marker.get() else { return false };
        cfg.provider() == ureq::tls::TlsProvider::Rustls
            && cfg.client_cert().is_none()
            && cfg.use_sni()
            && !cfg.disable_verification()
            && cfg.unversioned_rustls_crypto_provider().is_none()
            && Arc::ptr_eq(certs, expected)
    }

    fn matches_shared_tls(cfg: &ureq::tls::TlsConfig) -> bool {
        matches_marker_tls(cfg, &SHARED_MARKER)
    }

    fn matches_builtin_tls(cfg: &ureq::tls::TlsConfig) -> bool {
        matches_marker_tls(cfg, &BUILTIN_MARKER)
    }

    /// Connector produced by [`connector_for`] for custom `ureq::Agent::with_parts` agents.
    #[derive(Debug)]
    pub struct AgentConnector(AgentConnectorInner);

    #[derive(Debug)]
    enum AgentConnectorInner {
        Shared(&'static SharedConnector),
        Private(ureq::unversioned::transport::DefaultConnector),
    }

    impl ureq::unversioned::transport::Connector<()> for AgentConnector {
        type Out = Box<dyn ureq::unversioned::transport::Transport>;

        fn connect(
            &self,
            details: &ureq::unversioned::transport::ConnectionDetails,
            chained: Option<()>,
        ) -> Result<Option<Self::Out>, ureq::Error> {
            match &self.0 {
                AgentConnectorInner::Shared(c) if !details.needs_tls() => {
                    c.connect(details, chained)
                }
                AgentConnectorInner::Shared(_)
                    if matches_shared_tls(details.config.tls_config()) =>
                {
                    shared_connector().connect(details, chained)
                }
                AgentConnectorInner::Shared(_)
                    if matches_builtin_tls(details.config.tls_config()) =>
                {
                    shared_builtin_connector().connect(details, chained)
                }
                // Defensive fallback only when a request overrides TLS with custom roots/certs.
                AgentConnectorInner::Shared(_) => {
                    ureq::unversioned::transport::DefaultConnector::default()
                        .connect(details, chained)
                }
                AgentConnectorInner::Private(c) => c.connect(details, chained),
            }
        }
    }

    struct SharedConnector {
        inner: Box<
            dyn ureq::unversioned::transport::Connector<
                    (),
                    Out = Box<dyn ureq::unversioned::transport::Transport>,
                >,
        >,
    }

    impl fmt::Debug for SharedConnector {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("SharedConnector").finish()
        }
    }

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

    #[derive(Debug)]
    struct BoxTransportConnector;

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

    #[derive(Clone, Copy, Debug)]
    enum SharedTlsKind {
        SystemAndWebPki,
        BuiltinWebPki,
    }

    #[derive(Debug)]
    struct SharedRustlsConnector(SharedTlsKind);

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
            let host_bare = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
            let name = rustls::pki_types::ServerName::try_from(host_bare)
                .map_err(|_| ureq::Error::Tls("Rustls invalid dns name error"))?
                .to_owned();

            let config = match self.0 {
                SharedTlsKind::SystemAndWebPki => shared_rustls_config(),
                SharedTlsKind::BuiltinWebPki => builtin_rustls_config(),
            };
            let mut conn = rustls::ClientConnection::new(config, name)?;
            let mut sock = TransportAdapter::new(
                Box::new(transport) as Box<dyn ureq::unversioned::transport::Transport>,
                details.current_time.clone(),
            );
            sock.set_timeout(remaining_connect_timeout(details));
            conn.complete_io(&mut sock)?;
            let stream = rustls::StreamOwned { conn, sock };
            let input_sz = details.config.input_buffer_size();
            let output_sz = details.config.output_buffer_size();
            let buffers = LazyBuffers::new(input_sz, output_sz);
            let base_bytes = std::mem::size_of::<SharedRustlsTransport>()
                .saturating_add(RUSTLS_CONN_ESTIMATE_BYTES);
            let buf_budget = input_sz.saturating_add(output_sz);
            LIVE_POOL_BYTES.fetch_add(base_bytes, Ordering::Relaxed);
            Ok(Some(Either::B(SharedRustlsTransport {
                buffers,
                stream,
                base_bytes,
                buf_budget,
                buffers_counted: false,
            })))
        }
    }

    fn remaining_connect_timeout(
        details: &ureq::unversioned::transport::ConnectionDetails,
    ) -> ureq::unversioned::transport::NextTimeout {
        use ureq::unversioned::transport::time::{Duration as UreqDuration, Instant as UreqInstant};

        let mut timeout = details.timeout;
        if let (UreqDuration::Exact(limit), UreqInstant::Exact(now), UreqInstant::Exact(started)) =
            (timeout.after, (details.current_time)(), details.now)
        {
            timeout.after =
                UreqDuration::Exact(limit.saturating_sub(now.saturating_duration_since(started)));
        }
        timeout
    }

    struct SharedRustlsTransport {
        buffers: ureq::unversioned::transport::LazyBuffers,
        stream: rustls::StreamOwned<
            rustls::ClientConnection,
            ureq::unversioned::transport::TransportAdapter,
        >,
        base_bytes: usize,
        buf_budget: usize,
        buffers_counted: bool,
    }

    impl SharedRustlsTransport {
        #[inline]
        fn note_buffers_allocated(&mut self) {
            if !self.buffers_counted {
                self.buffers_counted = true;
                LIVE_POOL_BYTES.fetch_add(self.buf_budget, Ordering::Relaxed);
            }
        }
    }

    impl Drop for SharedRustlsTransport {
        fn drop(&mut self) {
            let total =
                self.base_bytes.saturating_add(if self.buffers_counted { self.buf_budget } else { 0 });
            LIVE_POOL_BYTES.fetch_sub(total, Ordering::Relaxed);
        }
    }

    impl fmt::Debug for SharedRustlsTransport {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("SharedRustlsTransport")
                .field("chained", &self.stream.sock.inner())
                .finish()
        }
    }

    impl ureq::unversioned::transport::Transport for SharedRustlsTransport {
        fn buffers(&mut self) -> &mut dyn ureq::unversioned::transport::Buffers {
            self.note_buffers_allocated();
            &mut self.buffers
        }

        fn transmit_output(
            &mut self,
            amount: usize,
            timeout: ureq::unversioned::transport::NextTimeout,
        ) -> Result<(), ureq::Error> {
            self.note_buffers_allocated();
            self.stream.get_mut().set_timeout(timeout);
            let output = &self.buffers.output()[..amount];
            self.stream.write_all(output)?;
            Ok(())
        }

        fn await_input(
            &mut self,
            timeout: ureq::unversioned::transport::NextTimeout,
        ) -> Result<bool, ureq::Error> {
            self.note_buffers_allocated();
            self.stream.get_mut().set_timeout(timeout);
            let input = self.buffers.input_append_buf();
            let amount = self.stream.read(input)?;
            self.buffers.input_appended(amount);
            Ok(amount > 0)
        }

        fn is_open(&mut self) -> bool { self.stream.get_mut().get_mut().is_open() }
        fn is_tls(&self) -> bool { true }
    }

    fn build_shared_connector(kind: SharedTlsKind) -> SharedConnector {
        use ureq::unversioned::transport::{ConnectProxyConnector, Connector, SocksConnector, TcpConnector};

        // ureq's own `DefaultConnector` order. Without `SocksConnector` a `socks5://` proxy's traffic
        // would silently go direct, because `TcpConnector` below it would open the socket itself.
        let chain = ()
            .chain(SocksConnector::default())
            .chain(ConnectProxyConnector::default())
            .chain(TcpConnector::default())
            .chain(SharedRustlsConnector(kind))
            .chain(BoxTransportConnector);
        SharedConnector { inner: Box::new(chain) }
    }

    fn shared_connector() -> &'static SharedConnector {
        static CONNECTOR: OnceLock<SharedConnector> = OnceLock::new();
        CONNECTOR.get_or_init(|| build_shared_connector(SharedTlsKind::SystemAndWebPki))
    }

    fn shared_builtin_connector() -> &'static SharedConnector {
        static CONNECTOR: OnceLock<SharedConnector> = OnceLock::new();
        CONNECTOR.get_or_init(|| build_shared_connector(SharedTlsKind::BuiltinWebPki))
    }

    /// Error from wrapping a connected [`std::net::TcpStream`] in TLS via [`TlsTcpStream::connect`].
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
    #[derive(Debug)]
    pub struct TlsTcpStream {
        stream: rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>,
    }

    impl Drop for TlsTcpStream {
        fn drop(&mut self) {
            LIVE_POOL_BYTES.fetch_sub(RUSTLS_CONN_ESTIMATE_BYTES, Ordering::Relaxed);
        }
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
            let host_bare = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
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
            LIVE_POOL_BYTES.fetch_add(RUSTLS_CONN_ESTIMATE_BYTES, Ordering::Relaxed);
            Ok(Self { stream: rustls::StreamOwned::new(conn, tcp) })
        }

        /// Underlying TCP socket handle (stable for the lifetime of this stream).
        pub fn tcp(&self) -> &std::net::TcpStream { self.stream.get_ref() }
        /// True when rustls has encrypted records waiting to flush to the underlying TCP socket.
        pub fn wants_write(&self) -> bool { self.stream.conn.wants_write() }
    }

    impl Read for TlsTcpStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> { self.stream.read(buf) }
    }

    impl Write for TlsTcpStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> { self.stream.write(buf) }
        fn flush(&mut self) -> std::io::Result<()> { self.stream.flush() }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    AgentConnector, TlsConnectError, TlsTcpStream, agent_config, agent_config_for, build_agent,
    builtin_agent_config, connector_for, estimated_bytes, estimated_pool_bytes,
    is_certificate_refusal, rustls_client_config, with_external_buffers,
};
