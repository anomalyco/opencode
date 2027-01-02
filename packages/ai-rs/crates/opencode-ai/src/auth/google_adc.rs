//! Google Application Default Credentials (ADC) for Vertex AI.
//!
//! Port of `packages/ai/src/protocols/utils/google-adc.ts` plus standard Google ADC file
//! discovery (`GOOGLE_APPLICATION_CREDENTIALS`, `CLOUDSDK_CONFIG`, well-known gcloud path,
//! and GCE metadata server), OAuth2 `authorized_user` token refresh, and `service_account`
//! RS256 JWT token exchange.

#[cfg(test)]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "reqwest-transport")]
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{Mutex, RwLock};

use crate::error::{AiError, AiErrorReason, Result, TransportOperation};
use crate::provider::AuthResolver;
use crate::secret::Secret;
use crate::transport::{BoxFuture, HttpRequest, Transport, map_transport_error};

pub const CLOUD_PLATFORM_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const METADATA_PROBE_URL: &str = "http://metadata.google.internal/computeMetadata/v1/";
const METADATA_TOKEN_URL: &str =
    "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token";
const METADATA_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
const TOKEN_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const TOKEN_REFRESH_SKEW: Duration = Duration::from_secs(60);
const MISSING_ADC_MESSAGE: &str = "Could not load the default credentials. Set GOOGLE_APPLICATION_CREDENTIALS or run `gcloud auth application-default login`.";

/// Parsed Google Application Default Credentials file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AdcCredentials {
    /// Authorized user variant.
    AuthorizedUser {
        /// Client ID.
        client_id: String,
        /// Client secret.
        client_secret: Secret,
        /// Refresh token.
        refresh_token: Secret,
        /// Token uri.
        token_uri: String,
        /// Quota project ID.
        quota_project_id: Option<String>,
    },
    /// Service account variant.
    ServiceAccount {
        /// Client email.
        client_email: String,
        /// Private key pem.
        private_key_pem: Secret,
        /// Token uri.
        token_uri: String,
        /// Project ID.
        project_id: Option<String>,
        /// Quota project ID.
        quota_project_id: Option<String>,
    },
    /// Metadata server variant.
    MetadataServer {
        /// Target URL of the request or resource.
        url: String,
        /// Quota project ID.
        quota_project_id: Option<String>,
    },
}

#[cfg(test)]
impl AdcCredentials {
    /// Return the configured Google Cloud quota project ID, if any.
    pub fn quota_project_id(&self) -> Option<&str> {
        match self {
            Self::AuthorizedUser {
                quota_project_id, ..
            }
            | Self::ServiceAccount {
                quota_project_id, ..
            }
            | Self::MetadataServer {
                quota_project_id, ..
            } => quota_project_id.as_deref(),
        }
    }
}

/// Environment lookup function used by ADC discovery (defaults to `std::env::var`).
pub type EnvReader = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

fn system_env_reader() -> EnvReader {
    Arc::new(|name| std::env::var(name).ok())
}

/// Build an [`EnvReader`] backed by an in-memory map (useful for isolated tests).
#[cfg(test)]
pub fn map_env_reader(vars: BTreeMap<String, String>) -> EnvReader {
    Arc::new(move |name| vars.get(name).cloned())
}

/// Discover Google Application Default Credentials using the provided environment reader,
/// honoring `CLOUDSDK_CONFIG` and `GOOGLE_CLOUD_QUOTA_PROJECT` overrides.
pub fn discover_credentials(
    env: &dyn Fn(&str) -> Option<String>,
) -> std::result::Result<AdcCredentials, String> {
    let env_quota = env("GOOGLE_CLOUD_QUOTA_PROJECT").filter(|s| !s.trim().is_empty());

    // 1. Explicit GOOGLE_APPLICATION_CREDENTIALS (uppercase or lowercase).
    if let Some(path) = env("GOOGLE_APPLICATION_CREDENTIALS")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| env("google_application_credentials").filter(|s| !s.trim().is_empty()))
    {
        return load_credentials_from_path(Path::new(&path), env_quota);
    }

    // 2. CLOUDSDK_CONFIG well-known file (honoring ~ / ~/ expansion, matching gcloud).
    if let Some(config_dir) = env("CLOUDSDK_CONFIG").filter(|s| !s.trim().is_empty()) {
        let dir = expand_home(&config_dir, env);
        let file = dir.join("application_default_credentials.json");
        if file.exists() {
            return load_credentials_from_path(&file, env_quota);
        }
    } else if let Some(file) = default_well_known_path(env)
        && file.exists()
    {
        return load_credentials_from_path(&file, env_quota);
    }

    Err(MISSING_ADC_MESSAGE.to_owned())
}

fn expand_home(raw: &str, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let home = env("HOME").or_else(|| env("USERPROFILE"));
    if raw == "~"
        && let Some(h) = &home
    {
        return PathBuf::from(h);
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(h) = &home
    {
        return PathBuf::from(h).join(rest);
    }
    PathBuf::from(raw)
}

fn default_well_known_path(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if cfg!(windows) {
        env("APPDATA").filter(|s| !s.trim().is_empty()).map(|dir| {
            PathBuf::from(dir)
                .join("gcloud")
                .join("application_default_credentials.json")
        })
    } else {
        env("HOME").filter(|s| !s.trim().is_empty()).map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("gcloud")
                .join("application_default_credentials.json")
        })
    }
}

#[derive(Deserialize)]
struct RawAdcFile {
    #[serde(rename = "type")]
    cred_type: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    refresh_token: Option<String>,
    client_email: Option<String>,
    private_key: Option<String>,
    token_uri: Option<String>,
    project_id: Option<String>,
    quota_project_id: Option<String>,
}

/// Parse an ADC JSON file at `path`, applying an optional `GOOGLE_CLOUD_QUOTA_PROJECT` override.
pub fn load_credentials_from_path(
    path: &Path,
    quota_override: Option<String>,
) -> std::result::Result<AdcCredentials, String> {
    let raw = std::fs::read_to_string(path).map_err(|err| {
        format!(
            "Failed to read credentials file `{}`: {err}",
            path.display()
        )
    })?;
    let parsed: RawAdcFile = serde_json::from_str(&raw).map_err(|err| {
        format!(
            "Failed to parse credentials file `{}`: {err}",
            path.display()
        )
    })?;
    let quota_project_id = quota_override.or(parsed.quota_project_id);
    match parsed.cred_type.as_deref() {
        Some("authorized_user") => {
            let client_id = parsed
                .client_id
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "authorized_user credentials missing client_id".to_owned())?;
            let client_secret = parsed
                .client_secret
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "authorized_user credentials missing client_secret".to_owned())?;
            let refresh_token = parsed
                .refresh_token
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "authorized_user credentials missing refresh_token".to_owned())?;
            Ok(AdcCredentials::AuthorizedUser {
                client_id,
                client_secret: Secret::new(client_secret),
                refresh_token: Secret::new(refresh_token),
                token_uri: parse_token_uri(parsed.token_uri)?,
                quota_project_id,
            })
        }
        Some("service_account") => {
            let client_email = parsed
                .client_email
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "service_account credentials missing client_email".to_owned())?;
            let private_key = parsed
                .private_key
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "service_account credentials missing private_key".to_owned())?;
            Ok(AdcCredentials::ServiceAccount {
                client_email,
                private_key_pem: Secret::new(private_key),
                token_uri: parse_token_uri(parsed.token_uri)?,
                project_id: parsed.project_id,
                quota_project_id,
            })
        }
        Some(other) => Err(format!("Unsupported Google ADC credential type `{other}`")),
        None => Err("Google ADC credentials file is missing `type`".to_owned()),
    }
}

#[derive(Debug, Clone)]
struct CachedToken {
    access_token: Secret,
    expires_at: Instant,
}

#[derive(Default)]
struct AdcState {
    credentials: Option<AdcCredentials>,
    token: Option<CachedToken>,
}

/// Caching Google Application Default Credentials [`AuthResolver`].
///
/// Failed credential loads are never cached, so a subsequent request retries discovery (for
/// example after `gcloud auth application-default login`).
pub struct GoogleAdcAuth {
    env: EnvReader,
    transport: Option<Arc<dyn Transport>>,
    state: RwLock<AdcState>,
    refresh_lock: Mutex<()>,
}

impl GoogleAdcAuth {
    /// Create a default ADC resolver using system environment variables and the default HTTP transport.
    pub fn new() -> Self {
        Self {
            env: system_env_reader(),
            transport: None,
            state: RwLock::new(AdcState::default()),
            refresh_lock: Mutex::new(()),
        }
    }

    /// Create an ADC resolver with explicit env lookup and HTTP transport (for offline tests).
    #[cfg(test)]
    pub fn with_env_and_transport(env: EnvReader, transport: Arc<dyn Transport>) -> Self {
        Self {
            env,
            transport: Some(transport),
            state: RwLock::new(AdcState::default()),
            refresh_lock: Mutex::new(()),
        }
    }

    /// Fetch or return a cached OAuth2 bearer access token.
    ///
    /// Uses a read lock on the hot cached-token fast path so concurrent callers do not serialize
    /// behind a mutex; serializes refreshes with a separate single-flight mutex so the `RwLock`
    /// is never held across network I/O.
    pub async fn access_token(&self) -> Result<Secret> {
        {
            let guard = self.state.read().await;
            if let Some(cached) = &guard.token
                && cached.expires_at.saturating_duration_since(Instant::now()) > TOKEN_REFRESH_SKEW
            {
                return Ok(cached.access_token.clone());
            }
        }

        let _refresh = self.refresh_lock.lock().await;
        let cached_creds = {
            let guard = self.state.read().await;
            if let Some(cached) = &guard.token
                && cached.expires_at.saturating_duration_since(Instant::now()) > TOKEN_REFRESH_SKEW
            {
                return Ok(cached.access_token.clone());
            }
            guard.credentials.clone()
        };

        let transport = self.resolve_transport()?;
        let creds = match cached_creds {
            Some(c) => c,
            None => {
                let loaded = discover_credentials_async(self.env.as_ref(), transport.as_ref())
                    .await
                    .map_err(adc_error)?;
                self.state.write().await.credentials = Some(loaded.clone());
                loaded
            }
        };
        let fetched = match fetch_token(&creds, transport.as_ref()).await {
            Ok(tok) => tok,
            Err(err) => {
                // Keep discovered credentials (such as MetadataServer) on retryable transport
                // failures so a retry does not fall back to a non-retryable discovery error.
                let mut guard = self.state.write().await;
                if !err.is_retryable() {
                    guard.credentials = None;
                }
                guard.token = None;
                return Err(err);
            }
        };
        let secret = fetched.access_token.clone();
        self.state.write().await.token = Some(fetched);
        Ok(secret)
    }

    fn resolve_transport(&self) -> Result<Arc<dyn Transport>> {
        if let Some(t) = &self.transport {
            return Ok(t.clone());
        }
        #[cfg(feature = "reqwest-transport")]
        {
            static SHARED_TRANSPORT: LazyLock<Arc<dyn Transport>> = LazyLock::new(|| {
                Arc::new(crate::transport::reqwest_transport::ReqwestTransport::default())
            });
            Ok(SHARED_TRANSPORT.clone())
        }
        #[cfg(not(feature = "reqwest-transport"))]
        {
            Err(adc_error(
                "No HTTP transport configured for Google ADC token refresh",
            ))
        }
    }
}

impl Default for GoogleAdcAuth {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthResolver for GoogleAdcAuth {
    fn resolve<'a>(
        &'a self,
        _provider: &'a str,
        override_key: Option<&'a Secret>,
    ) -> BoxFuture<'a, Result<Vec<(String, String)>>> {
        Box::pin(async move {
            if let Some(key) = override_key {
                let raw = key.expose();
                if raw.trim().is_empty() {
                    return Err(adc_error("Explicit access token is empty"));
                }
                return Ok(vec![("authorization".into(), format!("Bearer {raw}"))]);
            }
            let token = self.access_token().await?;
            Ok(vec![(
                "authorization".into(),
                format!("Bearer {}", token.expose()),
            )])
        })
    }
}

/// Discover ADC files first, then probe GCE metadata server reachability with a short timeout
/// before falling back to it (matching `google-auth-library` / `gcp-metadata`).
async fn discover_credentials_async(
    env: &(dyn Fn(&str) -> Option<String> + Send + Sync),
    transport: &dyn Transport,
) -> std::result::Result<AdcCredentials, String> {
    let initial = discover_credentials(env);
    let metadata_detection = env("METADATA_SERVER_DETECTION")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let env_quota = env("GOOGLE_CLOUD_QUOTA_PROJECT").filter(|s| !s.trim().is_empty());
    match initial {
        Ok(creds) => Ok(creds),
        Err(err) if err != MISSING_ADC_MESSAGE => Err(err),
        Err(_) => {
            if metadata_detection != "none" && is_metadata_server_available(transport).await {
                return Ok(AdcCredentials::MetadataServer {
                    url: METADATA_TOKEN_URL.to_owned(),
                    quota_project_id: env_quota,
                });
            }
            Err(MISSING_ADC_MESSAGE.to_owned())
        }
    }
}

async fn is_metadata_server_available(transport: &dyn Transport) -> bool {
    let mut req = HttpRequest::new("GET", METADATA_PROBE_URL);
    req.set_header("metadata-flavor", "Google");
    match tokio::time::timeout(METADATA_PROBE_TIMEOUT, transport.send(req)).await {
        Ok(Ok(resp)) => {
            resp.status < 400
                && resp
                    .header("metadata-flavor")
                    .is_some_and(|v| v.eq_ignore_ascii_case("google"))
        }
        _ => false,
    }
}

fn parse_token_uri(raw: Option<String>) -> std::result::Result<String, String> {
    let uri = raw
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_TOKEN_URI.to_owned());
    // The transport reports a malformed URL as a retryable network failure, so reject it here.
    match url::Url::parse(&uri) {
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => Ok(uri),
        _ => Err("Google ADC credentials have an invalid token_uri".to_owned()),
    }
}

fn adc_error(detail: impl Into<String>) -> AiError {
    AiError::new(
        AiErrorReason::Authentication,
        format!("Google Application Default Credentials: {}", detail.into()),
    )
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    expires_in: Option<u64>,
}

async fn fetch_token(creds: &AdcCredentials, transport: &dyn Transport) -> Result<CachedToken> {
    let request = token_request(creds).map_err(adc_error)?;
    let url = request.url.clone();
    // A connection, DNS, or timeout failure reaching the token endpoint is retryable, not a credential problem.
    let (status, text) = tokio::time::timeout(TOKEN_REQUEST_TIMEOUT, async {
        let response = transport
            .send(request)
            .await
            .map_err(|err| map_transport_error(err, TransportOperation::Request, &url))?;
        let status = response.status;
        let text = response
            .text()
            .await
            .map_err(|err| map_transport_error(err, TransportOperation::Read, &url))?;
        Ok::<_, AiError>((status, text))
    })
    .await
    .map_err(|_| {
        AiError::new(
            AiErrorReason::Timeout {
                scope: None,
                timeout: Some(TOKEN_REQUEST_TIMEOUT),
                operation: Some(TransportOperation::Request),
                url: Some(url.clone()),
            },
            format!(
                "Token request timed out after {}s",
                TOKEN_REQUEST_TIMEOUT.as_secs()
            ),
        )
    })??;
    parse_token(status, &text).map_err(adc_error)
}

fn token_request(creds: &AdcCredentials) -> std::result::Result<HttpRequest, String> {
    let request = match creds {
        AdcCredentials::AuthorizedUser {
            client_id,
            client_secret,
            refresh_token,
            token_uri,
            ..
        } => {
            let form = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("client_id", client_id)
                .append_pair("client_secret", client_secret.expose())
                .append_pair("refresh_token", refresh_token.expose())
                .append_pair("grant_type", "refresh_token")
                .finish();
            let mut req = HttpRequest::new("POST", token_uri);
            req.set_header("content-type", "application/x-www-form-urlencoded");
            req.body = Some(Bytes::from(form));
            req
        }
        AdcCredentials::ServiceAccount {
            client_email,
            private_key_pem,
            token_uri,
            ..
        } => {
            let assertion = sign_service_account_jwt(
                client_email,
                private_key_pem.expose(),
                token_uri,
                CLOUD_PLATFORM_SCOPE,
            )?;
            let form = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer")
                .append_pair("assertion", &assertion)
                .finish();
            let mut req = HttpRequest::new("POST", token_uri);
            req.set_header("content-type", "application/x-www-form-urlencoded");
            req.body = Some(Bytes::from(form));
            req
        }
        AdcCredentials::MetadataServer { url, .. } => {
            let mut req = HttpRequest::new("GET", url);
            req.set_header("metadata-flavor", "Google");
            req
        }
    };

    Ok(request)
}

fn parse_token(status: u16, text: &str) -> std::result::Result<CachedToken, String> {
    if status >= 400 {
        return Err(format!("Token endpoint returned HTTP {status}: {text}"));
    }
    let parsed: TokenResponse =
        serde_json::from_str(text).map_err(|err| format!("Invalid token JSON response: {err}"))?;
    let token = parsed
        .access_token
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| "Google ADC returned an empty access token".to_owned())?;
    const MAX_TOKEN_TTL: Duration = Duration::from_secs(365 * 24 * 3600);
    let ttl = Duration::from_secs(parsed.expires_in.unwrap_or(3600)).min(MAX_TOKEN_TTL);
    let expires_at = Instant::now().checked_add(ttl).unwrap_or_else(Instant::now);
    Ok(CachedToken {
        access_token: Secret::new(token),
        expires_at,
    })
}

fn decode_pem_pkcs8(pem: &str) -> std::result::Result<Vec<u8>, String> {
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    if body.is_empty() {
        return Err("Service account private_key PEM is empty".to_owned());
    }
    STANDARD
        .decode(body)
        .map_err(|err| format!("Invalid base64 in service account private_key PEM: {err}"))
}

fn sign_service_account_jwt(
    client_email: &str,
    private_key_pem: &str,
    token_uri: &str,
    scope: &str,
) -> std::result::Result<String, String> {
    let der = decode_pem_pkcs8(private_key_pem)?;
    let key_pair = ring::signature::RsaKeyPair::from_pkcs8(&der)
        .map_err(|err| format!("Invalid service account PKCS#8 RSA private key: {err}"))?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| format!("System clock error: {err}"))?
        .as_secs();
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = json!({
        "iss": client_email,
        "scope": scope,
        "aud": token_uri,
        "iat": now,
        "exp": now + 3600,
    });
    let payload = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&claims)
            .map_err(|err| format!("JWT claims serialization failed: {err}"))?,
    );
    let signing_input = format!("{header}.{payload}");
    let rng = ring::rand::SystemRandom::new();
    let mut signature = vec![0u8; key_pair.public().modulus_len()];
    key_pair
        .sign(
            &ring::signature::RSA_PKCS1_SHA256,
            &rng,
            signing_input.as_bytes(),
            &mut signature,
        )
        .map_err(|err| format!("Failed to sign service account JWT: {err}"))?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature);
    Ok(format!("{signing_input}.{sig_b64}"))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::transport::{HttpResponse, TransportError};

    struct MockTokenTransport {
        body: String,
        hits: AtomicUsize,
    }

    impl Transport for MockTokenTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            let body = self.body.clone();
            self.hits.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let mut headers = BTreeMap::new();
                headers.insert("content-type".into(), "application/json".into());
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(futures_util::stream::once(
                        async move { Ok(Bytes::from(body)) },
                    )),
                })
            })
        }
    }

    #[test]
    fn loads_cloudsdk_config_credentials_and_preserves_quota_project_overrides() {
        let dir = std::env::temp_dir().join(format!("vertex-adc-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let adc_path = dir.join("application_default_credentials.json");
        std::fs::write(
            &adc_path,
            serde_json::to_string(&json!({
                "type": "authorized_user",
                "client_id": "fixture-client",
                "client_secret": "fixture-secret",
                "refresh_token": "fixture-refresh-token",
                "quota_project_id": "file-quota"
            }))
            .unwrap(),
        )
        .unwrap();

        let mut env_map = BTreeMap::new();
        env_map.insert("HOME".into(), dir.to_string_lossy().into_owned());
        env_map.insert("CLOUDSDK_CONFIG".into(), dir.to_string_lossy().into_owned());
        env_map.insert(
            "GOOGLE_CLOUD_QUOTA_PROJECT".into(),
            "environment-quota".into(),
        );
        env_map.insert("METADATA_SERVER_DETECTION".into(), "none".into());
        let env = map_env_reader(env_map);

        let creds = discover_credentials(env.as_ref()).unwrap();
        match &creds {
            AdcCredentials::AuthorizedUser {
                refresh_token,
                quota_project_id,
                ..
            } => {
                assert_eq!(refresh_token.expose(), "fixture-refresh-token");
                assert_eq!(quota_project_id.as_deref(), Some("environment-quota"));
            }
            other => panic!("expected AuthorizedUser, got {other:?}"),
        }
        assert_eq!(creds.quota_project_id(), Some("environment-quota"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn retries_failed_adc_load_and_refreshes_and_caches_oauth_token() {
        let dir =
            std::env::temp_dir().join(format!("vertex-adc-retry-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let adc_path = dir.join("application_default_credentials.json");

        let mut env_map = BTreeMap::new();
        env_map.insert("HOME".into(), dir.to_string_lossy().into_owned());
        env_map.insert("CLOUDSDK_CONFIG".into(), dir.to_string_lossy().into_owned());
        env_map.insert("METADATA_SERVER_DETECTION".into(), "none".into());

        let token_transport = Arc::new(MockTokenTransport {
            body: r#"{"access_token":"oauth-tok-1","expires_in":3600}"#.into(),
            hits: AtomicUsize::new(0),
        });
        let adc =
            GoogleAdcAuth::with_env_and_transport(map_env_reader(env_map), token_transport.clone());

        let first_err = adc.access_token().await.unwrap_err();
        assert!(matches!(first_err.reason(), AiErrorReason::Authentication));
        assert!(
            first_err.message().contains(
                "Google Application Default Credentials: Could not load the default credentials"
            ),
            "got {}",
            first_err.message()
        );

        std::fs::write(&adc_path, r#"{"type":"fixture"}"#).unwrap();
        let second_err = adc.access_token().await.unwrap_err();
        assert!(matches!(second_err.reason(), AiErrorReason::Authentication));
        assert_ne!(second_err.message(), first_err.message());

        std::fs::write(
            &adc_path,
            r#"{"type":"authorized_user","client_id":"cid","client_secret":"csec","refresh_token":"rtok"}"#,
        )
        .unwrap();
        let t1 = adc.access_token().await.unwrap();
        let t2 = adc.access_token().await.unwrap();
        assert_eq!(t1.expose(), "oauth-tok-1");
        assert_eq!(t2.expose(), "oauth-tok-1");
        assert_eq!(token_transport.hits.load(Ordering::SeqCst), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reports_unreachable_token_endpoint_as_retryable_network_error() {
        struct UnreachableTransport;
        impl Transport for UnreachableTransport {
            fn send(
                &self,
                _request: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                Box::pin(async { Err(TransportError::new("dns error: oauth2.googleapis.com")) })
            }
        }

        let dir =
            std::env::temp_dir().join(format!("vertex-adc-token-unreach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("application_default_credentials.json"),
            r#"{"type":"authorized_user","client_id":"cid","client_secret":"csec","refresh_token":"rtok"}"#,
        )
        .unwrap();
        let mut env_map = BTreeMap::new();
        env_map.insert("HOME".into(), dir.to_string_lossy().into_owned());
        env_map.insert("CLOUDSDK_CONFIG".into(), dir.to_string_lossy().into_owned());
        env_map.insert("METADATA_SERVER_DETECTION".into(), "none".into());
        let adc = GoogleAdcAuth::with_env_and_transport(
            map_env_reader(env_map),
            Arc::new(UnreachableTransport),
        );
        let err = adc.access_token().await.unwrap_err();
        assert!(
            matches!(
                err.reason(),
                AiErrorReason::Network {
                    operation: TransportOperation::Request,
                    ..
                }
            ),
            "got {:?}",
            err.reason()
        );
        assert!(err.is_retryable());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reports_token_body_read_failure_as_retryable_network_error() {
        struct BrokenBodyTransport;
        impl Transport for BrokenBodyTransport {
            fn send(
                &self,
                _request: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                Box::pin(async {
                    Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: Box::pin(futures_util::stream::once(async {
                            Err(TransportError::new("connection reset while reading"))
                        })),
                    })
                })
            }
        }

        let creds = AdcCredentials::MetadataServer {
            url: METADATA_TOKEN_URL.to_owned(),
            quota_project_id: None,
        };
        let err = fetch_token(&creds, &BrokenBodyTransport).await.unwrap_err();
        assert!(
            matches!(
                err.reason(),
                AiErrorReason::Network {
                    operation: TransportOperation::Read,
                    ..
                }
            ),
            "got {:?}",
            err.reason()
        );
        assert!(err.is_retryable());
    }

    #[test]
    fn rejects_malformed_token_uri() {
        assert_eq!(parse_token_uri(None).as_deref(), Ok(DEFAULT_TOKEN_URI));
        assert!(parse_token_uri(Some("http://localhost:8080/token".to_owned())).is_ok());
        assert!(parse_token_uri(Some("not-a-url".to_owned())).is_err());
        assert!(parse_token_uri(Some("ftp://example.com/token".to_owned())).is_err());
    }

    #[tokio::test]
    async fn keeps_cached_credentials_on_retryable_error_and_clears_on_invalid_grant() {
        struct SequenceTransport(AtomicUsize);
        impl Transport for SequenceTransport {
            fn send(
                &self,
                _request: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                let step = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async move {
                    if step == 0 {
                        return Err(TransportError::new("temporary outage"));
                    }
                    Ok(HttpResponse {
                        status: 400,
                        headers: BTreeMap::new(),
                        body: Box::pin(futures_util::stream::once(async {
                            Ok(Bytes::from_static(br#"{"error":"invalid_grant"}"#))
                        })),
                    })
                })
            }
        }

        let mut env_map = BTreeMap::new();
        env_map.insert("METADATA_SERVER_DETECTION".into(), "none".into());
        let adc = GoogleAdcAuth::with_env_and_transport(
            map_env_reader(env_map),
            Arc::new(SequenceTransport(AtomicUsize::new(0))),
        );
        adc.state.write().await.credentials = Some(AdcCredentials::MetadataServer {
            url: METADATA_TOKEN_URL.to_owned(),
            quota_project_id: None,
        });

        let transient = adc.access_token().await.unwrap_err();
        assert!(transient.is_retryable());
        assert!(adc.state.read().await.credentials.is_some());

        let rejected = adc.access_token().await.unwrap_err();
        assert!(matches!(rejected.reason(), AiErrorReason::Authentication));
        assert!(!rejected.is_retryable());
        assert!(adc.state.read().await.credentials.is_none());
    }

    #[tokio::test]
    async fn probes_metadata_server_and_falls_through_when_unreachable() {
        struct UnreachableTransport;
        impl Transport for UnreachableTransport {
            fn send(
                &self,
                _request: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                Box::pin(async { Err(TransportError::new("dns error: metadata.google.internal")) })
            }
        }

        let dir =
            std::env::temp_dir().join(format!("vertex-adc-meta-unreach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut env_map = BTreeMap::new();
        env_map.insert("HOME".into(), dir.to_string_lossy().into_owned());
        env_map.insert("CLOUDSDK_CONFIG".into(), dir.to_string_lossy().into_owned());
        let adc = GoogleAdcAuth::with_env_and_transport(
            map_env_reader(env_map),
            Arc::new(UnreachableTransport),
        );
        let err = adc.access_token().await.unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::Authentication));
        assert!(
            err.message().contains(
                "Google Application Default Credentials: Could not load the default credentials"
            ),
            "expected clear missing-ADC message, got {}",
            err.message()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn uses_metadata_server_when_probe_succeeds() {
        struct GceMetadataTransport;
        impl Transport for GceMetadataTransport {
            fn send(
                &self,
                request: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                Box::pin(async move {
                    let mut headers = BTreeMap::new();
                    headers.insert("metadata-flavor".into(), "Google".into());
                    let body = if request.url == METADATA_PROBE_URL {
                        "instance/".to_owned()
                    } else {
                        r#"{"access_token":"gce-tok-1","expires_in":3600}"#.to_owned()
                    };
                    Ok(HttpResponse {
                        status: 200,
                        headers,
                        body: Box::pin(futures_util::stream::once(
                            async move { Ok(Bytes::from(body)) },
                        )),
                    })
                })
            }
        }

        let dir = std::env::temp_dir().join(format!("vertex-adc-meta-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut env_map = BTreeMap::new();
        env_map.insert("HOME".into(), dir.to_string_lossy().into_owned());
        env_map.insert("CLOUDSDK_CONFIG".into(), dir.to_string_lossy().into_owned());
        let adc = GoogleAdcAuth::with_env_and_transport(
            map_env_reader(env_map),
            Arc::new(GceMetadataTransport),
        );
        let tok = adc.access_token().await.unwrap();
        assert_eq!(tok.expose(), "gce-tok-1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn audit_huge_expires_in_does_not_panic() {
        let dir = std::env::temp_dir().join(format!("vertex-adc-audit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("application_default_credentials.json"),
            r#"{"type":"authorized_user","client_id":"cid","client_secret":"csec","refresh_token":"rtok"}"#,
        )
        .unwrap();
        let mut env_map = BTreeMap::new();
        env_map.insert("HOME".into(), dir.to_string_lossy().into_owned());
        env_map.insert("CLOUDSDK_CONFIG".into(), dir.to_string_lossy().into_owned());
        env_map.insert("METADATA_SERVER_DETECTION".into(), "none".into());
        let transport = Arc::new(MockTokenTransport {
            body: r#"{"access_token":"tok","expires_in":18446744073709551615}"#.into(),
            hits: AtomicUsize::new(0),
        });
        let adc = GoogleAdcAuth::with_env_and_transport(map_env_reader(env_map), transport);
        let token = adc.access_token().await.unwrap();
        assert_eq!(token.expose(), "tok");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_uppercase_credentials_env_does_not_shadow_lowercase() {
        let dir = std::env::temp_dir().join(format!("vertex-adc-env-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let adc_path = dir.join("adc.json");
        std::fs::write(
            &adc_path,
            r#"{"type":"authorized_user","client_id":"cid","client_secret":"csec","refresh_token":"lower-rtok"}"#,
        )
        .unwrap();

        let mut env_map = BTreeMap::new();
        env_map.insert("GOOGLE_APPLICATION_CREDENTIALS".into(), String::new());
        env_map.insert(
            "google_application_credentials".into(),
            adc_path.to_string_lossy().into_owned(),
        );
        let env = map_env_reader(env_map);
        let creds = discover_credentials(env.as_ref()).unwrap();
        match creds {
            AdcCredentials::AuthorizedUser { refresh_token, .. } => {
                assert_eq!(refresh_token.expose(), "lower-rtok");
            }
            other => panic!("expected AuthorizedUser, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn fetch_token_times_out_on_stalled_send_and_body() {
        struct StalledTransport {
            stall_body: bool,
        }
        impl Transport for StalledTransport {
            fn send(
                &self,
                _request: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                let stall_body = self.stall_body;
                Box::pin(async move {
                    if !stall_body {
                        return std::future::pending().await;
                    }
                    Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: Box::pin(futures_util::stream::pending()),
                    })
                })
            }
        }

        let creds = AdcCredentials::MetadataServer {
            url: METADATA_TOKEN_URL.to_owned(),
            quota_project_id: None,
        };
        for stall_body in [false, true] {
            let transport = StalledTransport { stall_body };
            let res =
                tokio::time::timeout(Duration::from_secs(60), fetch_token(&creds, &transport))
                    .await
                    .expect("fetch_token should enforce its own bounded timeout");
            let err = res.unwrap_err();
            assert!(
                matches!(err.reason(), AiErrorReason::Timeout { .. }) && err.is_retryable(),
                "expected retryable timeout error, got: {err:?}"
            );
            assert!(
                err.to_string().contains("timed out"),
                "expected timeout error, got: {err}"
            );
        }
    }

    #[tokio::test]
    async fn refresh_does_not_hold_state_write_lock_across_network_io() {
        struct GatedTransport {
            started: Arc<tokio::sync::Notify>,
            release: Arc<tokio::sync::Notify>,
            hits: AtomicUsize,
        }
        impl Transport for GatedTransport {
            fn send(
                &self,
                _request: HttpRequest,
            ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
                self.hits.fetch_add(1, Ordering::SeqCst);
                let started = self.started.clone();
                let release = self.release.clone();
                Box::pin(async move {
                    started.notify_waiters();
                    release.notified().await;
                    Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: Box::pin(futures_util::stream::once(async {
                            Ok(Bytes::from_static(
                                br#"{"access_token":"single-flight","expires_in":3600}"#,
                            ))
                        })),
                    })
                })
            }
        }

        let dir = std::env::temp_dir().join(format!("vertex-adc-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let adc_path = dir.join("adc.json");
        std::fs::write(
            &adc_path,
            r#"{"type":"authorized_user","client_id":"cid","client_secret":"csec","refresh_token":"rtok"}"#,
        )
        .unwrap();
        let mut env_map = BTreeMap::new();
        env_map.insert(
            "GOOGLE_APPLICATION_CREDENTIALS".into(),
            adc_path.to_string_lossy().into_owned(),
        );
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let transport = Arc::new(GatedTransport {
            started: started.clone(),
            release: release.clone(),
            hits: AtomicUsize::new(0),
        });
        let adc = Arc::new(GoogleAdcAuth::with_env_and_transport(
            map_env_reader(env_map),
            transport.clone(),
        ));

        let started_fut = started.notified();
        let adc1 = adc.clone();
        let t1 = tokio::spawn(async move { adc1.access_token().await });
        started_fut.await;

        assert!(
            adc.state.try_read().is_ok(),
            "state RwLock write guard must not be held across network I/O"
        );

        let adc2 = adc.clone();
        let t2 = tokio::spawn(async move { adc2.access_token().await });
        tokio::task::yield_now().await;
        release.notify_waiters();

        assert_eq!(t1.await.unwrap().unwrap().expose(), "single-flight");
        assert_eq!(t2.await.unwrap().unwrap().expose(), "single-flight");
        assert_eq!(transport.hits.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn service_account_jwt_signing_reaches_ring_without_rustls_ring() {
        let err = sign_service_account_jwt(
            "svc@example.iam.gserviceaccount.com",
            "AAAA",
            DEFAULT_TOKEN_URI,
            CLOUD_PLATFORM_SCOPE,
        )
        .unwrap_err();
        assert!(
            err.contains("Invalid service account PKCS#8 RSA private key"),
            "expected ring PKCS#8 parse error, got: {err}"
        );
    }
}
