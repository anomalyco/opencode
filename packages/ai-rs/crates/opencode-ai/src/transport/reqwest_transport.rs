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
            let is_post = method == reqwest::Method::POST;
            let mut builder = client.request(method, &request.url);
            for (name, value) in &request.headers {
                builder = builder.header(name, value);
            }
            match request.body {
                Some(body) => {
                    builder = builder.body(body);
                }
                None if is_post
                    && !request
                        .headers
                        .keys()
                        .any(|name| name.eq_ignore_ascii_case("content-length")) =>
                {
                    // Match Fetch / RFC 9110 §8.6: servers such as Google reject bodiless POSTs with HTTP 411 without it.
                    builder = builder.header(reqwest::header::CONTENT_LENGTH, "0");
                }
                None => {}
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

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::ReqwestTransport;
    use crate::transport::{HttpRequest, Transport};

    async fn capture_request(listener: &TcpListener) -> String {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = socket.read(&mut buf).await.unwrap();
            assert!(n > 0, "connection closed before the request headers ended");
            request.extend_from_slice(&buf[..n]);
        }
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        String::from_utf8(request).unwrap().to_ascii_lowercase()
    }

    #[tokio::test]
    async fn bodiless_post_sends_content_length_zero() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/v1beta/interactions/int_1/cancel",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move { capture_request(&listener).await });

        let transport = ReqwestTransport::default();
        let resp = transport.send(HttpRequest::new("POST", url)).await.unwrap();
        assert_eq!(resp.status, 200);

        let raw = server.await.unwrap();
        assert!(raw.starts_with("post /v1beta/interactions/int_1/cancel "));
        assert!(
            raw.contains("\r\ncontent-length: 0\r\n"),
            "expected Content-Length: 0 header on bodiless POST, got:\n{raw}"
        );
    }

    #[tokio::test]
    async fn bodiless_get_omits_content_length_and_post_with_body_keeps_its_length() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let get_raw = capture_request(&listener).await;
            let post_body_raw = capture_request(&listener).await;
            let explicit_cl_raw = capture_request(&listener).await;
            (get_raw, post_body_raw, explicit_cl_raw)
        });

        let transport = ReqwestTransport::default();

        let get_resp = transport
            .send(HttpRequest::new("GET", format!("{base}/status")))
            .await
            .unwrap();
        assert_eq!(get_resp.status, 200);

        let mut post_with_body = HttpRequest::new("POST", format!("{base}/submit"));
        post_with_body.body = Some(Bytes::from_static(b"hello"));
        let post_resp = transport.send(post_with_body).await.unwrap();
        assert_eq!(post_resp.status, 200);

        let mut explicit_cl = HttpRequest::new("POST", format!("{base}/cancel"));
        explicit_cl.set_header("content-length", "0");
        let explicit_resp = transport.send(explicit_cl).await.unwrap();
        assert_eq!(explicit_resp.status, 200);

        let (get_raw, post_body_raw, explicit_cl_raw) = server.await.unwrap();
        assert!(
            !get_raw.contains("content-length:"),
            "unexpected Content-Length on GET:\n{get_raw}"
        );
        assert!(
            post_body_raw.contains("\r\ncontent-length: 5\r\n"),
            "expected Content-Length: 5 on POST with body, got:\n{post_body_raw}"
        );
        assert_eq!(
            explicit_cl_raw.matches("\r\ncontent-length:").count(),
            1,
            "expected single Content-Length header when caller already set it, got:\n{explicit_cl_raw}"
        );
    }
}
