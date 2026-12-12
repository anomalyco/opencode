//! `reqwest` + `rustls` (`ring` + `rustls-platform-verifier`) implementation of [`Transport`],
//! following `packages/cli-rs/crates/api/src/transport.rs`.

use std::collections::BTreeMap;
#[cfg(feature = "rustls-ring")]
use std::sync::OnceLock;
use std::sync::{Arc, LazyLock};

use futures_util::StreamExt;
#[cfg(feature = "rustls-ring")]
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
#[cfg(feature = "rustls-ring")]
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
#[cfg(feature = "rustls-ring")]
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::transport::{
    BoxFuture, HttpRequest, HttpResponse, RedirectMode, Transport, TransportError,
};

const IDLE_CONNECTIONS_PER_HOST: usize = 8;

/// Default `reqwest`-backed HTTP transport.
#[derive(Debug, Clone)]
pub struct ReqwestTransport {
    client: reqwest::Client,
    manual_redirect_client: reqwest::Client,
}

impl ReqwestTransport {
    /// Send requests through `client`. Requests with [`RedirectMode::Manual`] (credentialed media downloads) go
    /// through the crate's default client that doesn't follow redirects, because `client` would forward their
    /// credentials to every redirect target. If `client` sets a proxy, root certificates or other options those
    /// downloads need, pass a matching client built with `redirect(reqwest::redirect::Policy::none())` to
    /// [`Self::with_manual_redirect_client`].
    pub fn new(client: reqwest::Client) -> Self {
        static MANUAL_REDIRECT_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
            client_builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("reqwest client builds")
        });
        Self {
            client,
            manual_redirect_client: MANUAL_REDIRECT_CLIENT.clone(),
        }
    }

    /// Use `client` for requests with [`RedirectMode::Manual`]. It must not follow redirects.
    pub fn with_manual_redirect_client(mut self, client: reqwest::Client) -> Self {
        self.manual_redirect_client = client;
        self
    }

    /// Build a `reqwest::Client` using the crate's configured TLS backend.
    pub fn default_client() -> reqwest::Client {
        static CLIENT: LazyLock<reqwest::Client> =
            LazyLock::new(|| client_builder().build().expect("reqwest client builds"));
        CLIENT.clone()
    }
}

fn client_builder() -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder().pool_max_idle_per_host(IDLE_CONNECTIONS_PER_HOST);
    #[cfg(feature = "rustls-ring")]
    let builder = builder.tls_backend_preconfigured(rustls::ClientConfig::clone(&tls_config()));
    builder
}

impl Default for ReqwestTransport {
    fn default() -> Self {
        Self::new(Self::default_client())
    }
}

impl Transport for ReqwestTransport {
    fn send(
        &self,
        request: HttpRequest,
    ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            let method = reqwest::Method::from_bytes(request.method.as_bytes()).map_err(|e| {
                TransportError::new(format!("Invalid HTTP method {}: {e}", request.method))
            })?;
            let client = match request.redirect {
                RedirectMode::Follow => &self.client,
                RedirectMode::Manual => &self.manual_redirect_client,
            };
            let mut builder = client.request(method, &request.url);
            for (name, value) in &request.headers {
                builder = builder.header(name, value);
            }
            if let Some(body) = request.body {
                builder = builder.body(body);
            }
            let response = builder
                .send()
                .await
                .map_err(|err| TransportError::from_reqwest(&err))?;
            let status = response.status().as_u16();
            let headers: BTreeMap<String, String> = response
                .headers()
                .iter()
                .filter_map(|(name, value)| {
                    value
                        .to_str()
                        .ok()
                        .map(|v| (name.as_str().to_ascii_lowercase(), v.to_owned()))
                })
                .collect();
            let body = Box::pin(
                response
                    .bytes_stream()
                    .map(|chunk| chunk.map_err(|err| TransportError::from_reqwest(&err))),
            );
            Ok(HttpResponse {
                status,
                headers,
                body,
            })
        })
    }
}

impl TransportError {
    fn from_reqwest(err: &reqwest::Error) -> Self {
        let message = describe_error(err);
        let is_timeout = err.is_timeout();
        Self {
            message,
            code: None,
            is_timeout,
        }
    }
}

fn describe_error(error: &dyn std::error::Error) -> String {
    match std::iter::successors(error.source(), |source| source.source()).last() {
        Some(root) => format!("{error}: {root}"),
        None => error.to_string(),
    }
}

#[cfg(feature = "rustls-ring")]
fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
        // Match packages/cli-rs: ring avoids CMake/NASM build requirements of aws-lc-sys.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .expect("ring supports default TLS versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PlatformVerifier {
                provider,
                verifier: OnceLock::new(),
            }))
            .with_no_client_auth();
        Arc::new(config)
    });
    CONFIG.clone()
}

#[cfg(feature = "rustls-ring")]
#[derive(Debug)]
struct PlatformVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
    verifier: OnceLock<std::result::Result<rustls_platform_verifier::Verifier, rustls::Error>>,
}

#[cfg(feature = "rustls-ring")]
impl PlatformVerifier {
    fn get(&self) -> std::result::Result<&rustls_platform_verifier::Verifier, rustls::Error> {
        self.verifier
            .get_or_init(|| rustls_platform_verifier::Verifier::new(self.provider.clone()))
            .as_ref()
            .map_err(Clone::clone)
    }
}

#[cfg(feature = "rustls-ring")]
impl ServerCertVerifier for PlatformVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        self.get()?
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.get()?.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.get()?.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
