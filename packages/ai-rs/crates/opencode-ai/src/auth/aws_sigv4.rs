//! Pure-Rust AWS Signature Version 4 (SigV4) request signer and credential resolution
//! for Amazon Bedrock (`bedrock`) and Bedrock Mantle (`bedrock-mantle`).
//!
//! Port of `packages/ai/src/protocols/utils/bedrock-auth.ts`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use ring::{digest, hmac};

use crate::error::{AiError, AiErrorReason, Result};
use crate::provider::AuthSource;
use crate::secret::Secret;
use crate::transport::HttpRequest;

/// AWS credentials for SigV4 signing.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct AwsCredentials {
    /// Region.
    pub region: String,
    /// Access key ID.
    pub access_key_id: String,
    /// Secret access key.
    pub secret_access_key: Secret,
    /// Session token.
    pub session_token: Option<Secret>,
}

impl AwsCredentials {
    /// Create a new `AwsCredentials`.
    pub fn new(
        region: impl Into<String>,
        access_key_id: impl Into<String>,
        secret_access_key: impl Into<Secret>,
    ) -> Self {
        Self {
            region: region.into(),
            access_key_id: access_key_id.into(),
            secret_access_key: secret_access_key.into(),
            session_token: None,
        }
    }

    /// Set session token.
    pub fn session_token(mut self, token: impl Into<Secret>) -> Self {
        self.session_token = Some(token.into());
        self
    }
}

/// Authentication mode for Amazon Bedrock (`auto`, `bearer`, or `sigv4`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum AwsAuthMode {
    /// Bearer token (`api_key` or `AWS_BEARER_TOKEN_BEDROCK`) wins over SigV4.
    #[default]
    Auto,
    /// Require bearer token (`api_key` or `AWS_BEARER_TOKEN_BEDROCK`).
    Bearer,
    /// Always sign with SigV4, ignoring any ambient `AWS_BEARER_TOKEN_BEDROCK`.
    SigV4,
}

/// Dynamic credential callback invoked on every request (for rotation or external SDK chains).
pub type AwsCredentialProvider = Arc<dyn Fn() -> Result<AwsCredentials> + Send + Sync>;

/// Where SigV4 credentials come from on each request.
#[derive(Clone)]
#[non_exhaustive]
pub enum AwsCredentialSource {
    /// Static variant.
    Static(AwsCredentials),
    /// Default chain variant.
    DefaultChain {
        /// Region.
        region: String,
        /// Profile.
        profile: Option<String>,
    },
    /// Provider variant.
    Provider(AwsCredentialProvider),
}

impl std::fmt::Debug for AwsCredentialSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Static(creds) => f.debug_tuple("Static").field(creds).finish(),
            Self::DefaultChain { region, profile } => f
                .debug_struct("DefaultChain")
                .field("region", region)
                .field("profile", profile)
                .finish(),
            Self::Provider(_) => f.write_str("Provider(..)"),
        }
    }
}

impl From<AwsCredentials> for AwsCredentialSource {
    fn from(credentials: AwsCredentials) -> Self {
        Self::Static(credentials)
    }
}

impl AwsCredentialSource {
    /// Construct a dynamic credential source invoked fresh on every SigV4-signed request.
    pub fn provider(f: impl Fn() -> Result<AwsCredentials> + Send + Sync + 'static) -> Self {
        Self::Provider(Arc::new(f))
    }

    /// Resolve credentials fresh for one request, pinning the signing region to `pinned_region`.
    pub fn resolve(&self, pinned_region: &str) -> Result<AwsCredentials> {
        let mut creds = match self {
            Self::Static(c) => c.clone(),
            Self::DefaultChain { region, profile } => {
                resolve_default_chain(region, profile.as_deref())?
            }
            Self::Provider(f) => f()?,
        };
        creds.region = pinned_region.to_owned();
        Ok(creds)
    }
}

/// Resolve AWS region: explicit setting -> `credentials.region` -> `AWS_REGION` -> `AWS_DEFAULT_REGION` -> `"us-east-1"`.
pub fn resolve_region(region: Option<&str>, credentials: Option<&AwsCredentials>) -> String {
    if let Some(r) = region.filter(|s| !s.trim().is_empty()) {
        return r.trim().to_owned();
    }
    if let Some(r) = credentials
        .map(|c| c.region.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        return r.trim().to_owned();
    }
    for var in ["AWS_REGION", "AWS_DEFAULT_REGION"] {
        if let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            return val.trim().to_owned();
        }
    }
    "us-east-1".to_owned()
}

/// Resolve bearer token: per-request override -> configured key -> `AWS_BEARER_TOKEN_BEDROCK`.
/// Returns `None` in `AwsAuthMode::SigV4`.
///
/// Explicit empty or whitespace-only `override_key` / `configured` values are preserved so
/// `bedrock_auth` rejects them with `AiErrorReason::Authentication` instead of falling back to
/// `AWS_BEARER_TOKEN_BEDROCK` or SigV4 (matching `@opencode/ai`).
pub fn resolve_bearer_token(
    configured: Option<&Secret>,
    override_key: Option<&Secret>,
    mode: AwsAuthMode,
) -> Option<Secret> {
    resolve_bearer_token_with_env(configured, override_key, mode, &|name| {
        std::env::var(name).ok()
    })
}

fn resolve_bearer_token_with_env(
    configured: Option<&Secret>,
    override_key: Option<&Secret>,
    mode: AwsAuthMode,
    read_env: &dyn Fn(&str) -> Option<String>,
) -> Option<Secret> {
    if mode == AwsAuthMode::SigV4 {
        return None;
    }
    if let Some(key) = override_key {
        return Some(key.clone());
    }
    if let Some(key) = configured {
        return Some(key.clone());
    }
    read_env("AWS_BEARER_TOKEN_BEDROCK")
        .filter(|v| !v.trim().is_empty())
        .map(Secret::new)
}

/// Build an [`AuthSource`] implementing Amazon Bedrock / Mantle auth precedence:
/// bearer wins over SigV4 (unless `mode == SigV4`), explicit static credentials win over the
/// default chain, and the signing region always matches `pinned_region`.
pub fn bedrock_auth(
    api_key: Option<Secret>,
    credentials: AwsCredentialSource,
    pinned_region: String,
    service: &'static str,
    mode: AwsAuthMode,
) -> AuthSource {
    AuthSource::custom(move |request, override_key| {
        if let Some(token) = resolve_bearer_token(api_key.as_ref(), override_key, mode) {
            let raw = crate::provider::validate_explicit_key("amazon-bedrock", &token)?;
            if !request.headers.contains_key("authorization") {
                request.set_header("authorization", format!("Bearer {raw}"));
            }
            return Ok(());
        }
        if mode == AwsAuthMode::Bearer {
            return Err(AiError::new(
                AiErrorReason::Authentication,
                "Amazon Bedrock bearer auth requires apiKey or AWS_BEARER_TOKEN_BEDROCK",
            )
            .with_code(Some("missing_amazon-bedrock_api_key".into())));
        }
        let creds = credentials.resolve(&pinned_region)?;
        sign_request(request, &creds, service, None)
    })
}

/// Resolve AWS credentials fresh from environment variables (`AWS_ACCESS_KEY_ID`,
/// `AWS_SECRET_ACCESS_KEY`, optional `AWS_SESSION_TOKEN`) or static profile entries in
/// `AWS_SHARED_CREDENTIALS_FILE` (`~/.aws/credentials`) and `AWS_CONFIG_FILE` (`~/.aws/config`).
///
/// Re-reads files on every call so rotated static credentials on disk take effect without a restart.
///
/// Note: Unlike the TypeScript SDK's `@aws-sdk/credential-providers` default chain, this built-in
/// zero-dependency resolver does not execute AWS SSO caches, STS assume-role (`role_arn`),
/// `credential_process`, web identity tokens, or ECS/IMDS metadata requests. For those credential
/// sources (or to avoid synchronous disk reads on the async compile path), supply a custom
/// [`AwsCredentialSource::Provider`] via `AmazonBedrockBuilder::credentials(AwsCredentialSource::provider(...))`.
/// Because the callback is synchronous, callers bridging an async loader (such as `aws-config`'s
/// `ProvideCredentials`) should refresh credentials in a background task into shared state (e.g.
/// `Arc<RwLock<AwsCredentials>>`) and return a cloned snapshot from the callback.
pub fn resolve_default_chain(region: &str, profile: Option<&str>) -> Result<AwsCredentials> {
    resolve_default_chain_with_env(region, profile, &|name| std::env::var(name).ok())
}

fn resolve_default_chain_with_env(
    region: &str,
    profile: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<AwsCredentials> {
    // When no explicit profile is requested, check standard AWS environment variables first.
    if profile.is_none()
        && let (Some(access_key_id), Some(secret_access_key)) =
            (env("AWS_ACCESS_KEY_ID"), env("AWS_SECRET_ACCESS_KEY"))
        && !access_key_id.trim().is_empty()
        && !secret_access_key.trim().is_empty()
    {
        let session_token = env("AWS_SESSION_TOKEN")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .map(Secret::new);
        return Ok(AwsCredentials {
            region: region.to_owned(),
            access_key_id: access_key_id.trim().to_owned(),
            secret_access_key: Secret::new(secret_access_key.trim().to_owned()),
            session_token,
        });
    }

    let profile_name = profile
        .map(str::to_owned)
        .or_else(|| env("AWS_PROFILE").filter(|v| !v.trim().is_empty()))
        .or_else(|| env("AWS_DEFAULT_PROFILE").filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "default".to_owned());

    for (path, is_config) in shared_aws_files(env) {
        if let Ok(contents) = std::fs::read_to_string(&path)
            && let Some(creds) = parse_ini_profile(&contents, &profile_name, is_config, region)
        {
            return Ok(creds);
        }
    }

    Err(AiError::new(
        AiErrorReason::Authentication,
        format!(
            "AWS default credential chain failed: no credentials found for profile `{profile_name}`"
        ),
    )
    .with_code(Some("aws_credentials_not_found".into())))
}

fn shared_aws_files(env: &dyn Fn(&str) -> Option<String>) -> Vec<(PathBuf, bool)> {
    let mut files = Vec::new();
    if let Some(p) = env("AWS_SHARED_CREDENTIALS_FILE").filter(|p| !p.trim().is_empty()) {
        files.push((PathBuf::from(p), false));
    } else if let Some(home) = home_dir(env) {
        files.push((home.join(".aws").join("credentials"), false));
    }
    if let Some(p) = env("AWS_CONFIG_FILE").filter(|p| !p.trim().is_empty()) {
        files.push((PathBuf::from(p), true));
    } else if let Some(home) = home_dir(env) {
        files.push((home.join(".aws").join("config"), true));
    }
    files
}

fn home_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    env("HOME")
        .or_else(|| env("USERPROFILE"))
        .map(PathBuf::from)
}

fn parse_ini_profile(
    contents: &str,
    profile: &str,
    is_config: bool,
    region: &str,
) -> Option<AwsCredentials> {
    let mut in_section = false;
    let mut access_key_id: Option<String> = None;
    let mut secret_access_key: Option<String> = None;
    let mut session_token: Option<String> = None;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let section = header.trim();
            in_section = if is_config && profile != "default" {
                section
                    .strip_prefix("profile ")
                    .map(str::trim)
                    .is_some_and(|name| name == profile)
            } else {
                section == profile
                    || (is_config
                        && section
                            .strip_prefix("profile ")
                            .map(str::trim)
                            .is_some_and(|name| name == profile))
            };
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().to_owned();
        match key.as_str() {
            "aws_access_key_id" if !value.is_empty() => access_key_id = Some(value),
            "aws_secret_access_key" if !value.is_empty() => secret_access_key = Some(value),
            "aws_session_token" if !value.is_empty() => session_token = Some(value),
            _ => {}
        }
    }

    Some(AwsCredentials {
        region: region.to_owned(),
        access_key_id: access_key_id?,
        secret_access_key: Secret::new(secret_access_key?),
        session_token: session_token.map(Secret::new),
    })
}

/// Sign `request` in-place using AWS Signature Version 4 (`AWS4-HMAC-SHA256`).
///
/// Pass `now_utc = Some("YYYYMMDDTHHMMSSZ")` for deterministic tests; `None` reads the current UTC clock.
pub fn sign_request(
    request: &mut HttpRequest,
    credentials: &AwsCredentials,
    service: &str,
    now_utc: Option<&str>,
) -> Result<()> {
    let parsed_url = url::Url::parse(&request.url).map_err(|err| {
        AiError::invalid_request(format!("SigV4 invalid URL `{}`: {err}", request.url))
    })?;
    let host = format_host(&parsed_url)?;

    let amz_date = match now_utc {
        Some(ts) => ts.to_owned(),
        None => format_utc_now(),
    };
    if amz_date.len() < 8 {
        return Err(AiError::invalid_request(format!(
            "Invalid SigV4 timestamp `{amz_date}`"
        )));
    }
    let date_stamp = &amz_date[..8];

    // Ensure content-type and AWS date/token headers are set before signing.
    if !request.headers.contains_key("content-type") {
        request.set_header("content-type", "application/json");
    }
    request.headers.remove("authorization");
    request.set_header("x-amz-date", amz_date.clone());
    if let Some(token) = credentials
        .session_token
        .as_ref()
        .filter(|t| !t.expose().is_empty())
    {
        request.set_header("x-amz-security-token", token.expose().to_owned());
    }

    let canonical_uri = encode_canonical_uri(parsed_url.path());
    let canonical_query = encode_canonical_query(&parsed_url);

    // Match `aws4fetch` `UNSIGNABLE_HEADERS`: sign URL `host` plus all other request headers
    // except the unsignable set.
    const UNSIGNABLE_HEADERS: &[&str] = &[
        "authorization",
        "content-type",
        "content-length",
        "user-agent",
        "presigned-expires",
        "expect",
        "x-amzn-trace-id",
        "range",
        "connection",
    ];
    let mut signed_map: BTreeMap<String, String> = BTreeMap::new();
    signed_map.insert("host".into(), host);
    for (name, value) in &request.headers {
        let lower = name.to_ascii_lowercase();
        if lower != "host" && !UNSIGNABLE_HEADERS.contains(&lower.as_str()) {
            signed_map.insert(lower, normalize_header_value(value));
        }
    }

    let mut canonical_headers = String::new();
    let mut signed_header_names = Vec::with_capacity(signed_map.len());
    for (k, v) in &signed_map {
        canonical_headers.push_str(k);
        canonical_headers.push(':');
        canonical_headers.push_str(v);
        canonical_headers.push('\n');
        signed_header_names.push(k.as_str());
    }
    let signed_headers = signed_header_names.join(";");

    let payload_bytes = request.body.as_deref().unwrap_or(&[]);
    let payload_hash = sha256_hex(payload_bytes);

    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        request.method.to_ascii_uppercase(),
        canonical_uri,
        canonical_query,
        canonical_headers,
        signed_headers,
        payload_hash,
    );

    let credential_scope = format!("{date_stamp}/{}/{service}/aws4_request", credentials.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes()),
    );

    let k_secret = format!("AWS4{}", credentials.secret_access_key.expose());
    let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, credentials.region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
        credentials.access_key_id
    );
    request.set_header("authorization", authorization);
    Ok(())
}

fn format_host(url: &url::Url) -> Result<String> {
    let host = url
        .host_str()
        .ok_or_else(|| AiError::invalid_request(format!("SigV4 URL has no host: {url}")))?;
    match (url.scheme(), url.port()) {
        ("http", Some(80)) | ("https", Some(443)) | (_, None) => Ok(host.to_owned()),
        (_, Some(port)) => Ok(format!("{host}:{port}")),
    }
}

/// AWS SigV4 canonical URI for non-S3 services double-encodes existing `%` escapes
/// (so `/model/us.amazon.nova-micro-v1%3A0/converse-stream` becomes `/model/us.amazon.nova-micro-v1%253A0/converse-stream`).
fn encode_canonical_uri(path: &str) -> String {
    if path.is_empty() {
        return "/".to_owned();
    }
    let mut out = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        if b == b'/' || is_unreserved(b) {
            out.push(b as char);
        } else {
            push_pct_encoded(&mut out, b);
        }
    }
    out
}

fn encode_canonical_query(url: &url::Url) -> String {
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (uri_encode(&k), uri_encode(&v)))
        .collect();
    pairs.sort();
    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn uri_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            push_pct_encoded(&mut out, b);
        }
    }
    out
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
}

fn push_pct_encoded(out: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(HEX[(byte >> 4) as usize] as char);
    out.push(HEX[(byte & 0x0F) as usize] as char);
}

fn normalize_header_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = false;
    for ch in value.trim().chars() {
        if ch == ' ' || ch == '\t' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn sha256_hex(data: &[u8]) -> String {
    let d = digest::digest(&digest::SHA256, data);
    hex_lower(d.as_ref())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let signing_key = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&signing_key, data).as_ref().to_vec()
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn format_utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_unix_utc(secs)
}

/// Format Unix epoch seconds as `YYYYMMDDTHHMMSSZ` using Howard Hinnant's civil-from-days algorithm.
pub(crate) fn format_unix_utc(epoch_secs: u64) -> String {
    let days = (epoch_secs / 86_400) as i64;
    let rem = epoch_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}{m:02}{d:02}T{hour:02}{minute:02}{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    #[test]
    fn matches_aws4fetch_golden_signature_for_bedrock_converse() {
        let mut req = HttpRequest::new(
            "POST",
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.amazon.nova-micro-v1%3A0/converse-stream",
        );
        req.set_header("content-type", "application/json");
        req.body = Some(Bytes::from_static(
            br#"{"modelId":"us.amazon.nova-micro-v1:0","messages":[]}"#,
        ));

        let creds = AwsCredentials::new(
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        );
        sign_request(&mut req, &creds, "bedrock", Some("20261211T120000Z")).unwrap();

        assert_eq!(
            req.headers.get("x-amz-date").map(String::as_str),
            Some("20261211T120000Z")
        );
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some(
                "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20261211/us-east-1/bedrock/aws4_request, SignedHeaders=host;x-amz-date, Signature=eb2fa677f87427eadb9802a4db9e398d2c40e179f2e48579dc9b4fe8e3c226a0"
            )
        );
    }

    #[test]
    fn includes_session_token_in_signed_headers_when_present() {
        let mut req = HttpRequest::new(
            "POST",
            "https://bedrock-mantle.us-west-1.api.aws/v1/chat/completions",
        );
        req.body = Some(Bytes::from_static(b"{}"));
        let creds = AwsCredentials::new("us-west-1", "ASIAEXAMPLE", "secret-key")
            .session_token("session-token-123");

        sign_request(&mut req, &creds, "bedrock-mantle", Some("20261211T120000Z")).unwrap();

        assert_eq!(
            req.headers.get("x-amz-security-token").map(String::as_str),
            Some("session-token-123")
        );
        let auth = req.headers.get("authorization").unwrap();
        assert!(auth.contains("/us-west-1/bedrock-mantle/aws4_request"));
        assert!(auth.contains("SignedHeaders=host;x-amz-date;x-amz-security-token"));
    }

    #[test]
    fn parses_ini_shared_credentials_and_config_profiles() {
        let creds_ini = r#"
[default]
aws_access_key_id = AKIADEFAULT
aws_secret_access_key = default-secret

[work]
aws_access_key_id = AKIAWORK
aws_secret_access_key = work-secret
aws_session_token = work-token
"#;
        let parsed = parse_ini_profile(creds_ini, "work", false, "eu-west-1").unwrap();
        assert_eq!(parsed.access_key_id, "AKIAWORK");
        assert_eq!(parsed.secret_access_key.expose(), "work-secret");
        assert_eq!(parsed.session_token.unwrap().expose(), "work-token");
        assert_eq!(parsed.region, "eu-west-1");

        let config_ini = r#"
[profile staging]
aws_access_key_id = AKIASTAGING
aws_secret_access_key = staging-secret
"#;
        let parsed_cfg = parse_ini_profile(config_ini, "staging", true, "us-east-2").unwrap();
        assert_eq!(parsed_cfg.access_key_id, "AKIASTAGING");
        assert!(parse_ini_profile(config_ini, "missing", true, "us-east-2").is_none());
    }

    #[test]
    fn formats_unix_epoch_to_amz_utc_date() {
        assert_eq!(format_unix_utc(0), "19700101T000000Z");
        // 2026-12-11T12:00:00Z
        assert_eq!(format_unix_utc(1_796_990_400), "20261211T120000Z");
    }

    #[test]
    fn signs_all_headers_except_aws4fetch_unsignable_and_skips_empty_session_token() {
        let mut req = HttpRequest::new(
            "POST",
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.amazon.nova-micro-v1%3A0/converse-stream",
        );
        for (k, v) in [
            ("content-type", "application/json"),
            ("content-length", "55"),
            ("user-agent", "opencode/1.0"),
            ("authorization", "Bearer stale"),
            ("presigned-expires", "60"),
            ("expect", "100-continue"),
            ("x-amzn-trace-id", "Root=1-abc"),
            ("range", "bytes=0-10"),
            ("connection", "keep-alive"),
            ("accept", "application/vnd.amazon.eventstream"),
            ("x-custom-header", "  hello   world  "),
            ("x-amz-target", "AmazonBedrock.ConverseStream"),
            ("x-amz-trace-id", "not-unsignable"),
            ("host", "ignored.example.com"),
        ] {
            req.set_header(k, v);
        }
        req.body = Some(Bytes::from_static(
            br#"{"modelId":"us.amazon.nova-micro-v1:0","messages":[]}"#,
        ));

        let creds = AwsCredentials::new(
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        )
        .session_token("");
        sign_request(&mut req, &creds, "bedrock", Some("20261211T120000Z")).unwrap();

        assert!(!req.headers.contains_key("x-amz-security-token"));
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some(
                "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20261211/us-east-1/bedrock/aws4_request, SignedHeaders=accept;host;x-amz-date;x-amz-target;x-amz-trace-id;x-custom-header, Signature=80e0ee8841addaf011687735dd32fff3b808a394eb1b40de73495c463ae44a76"
            )
        );
    }

    #[test]
    fn default_chain_trims_env_session_token() {
        let mut vars = BTreeMap::new();
        vars.insert("AWS_ACCESS_KEY_ID".to_owned(), "AKIAENV".to_owned());
        vars.insert("AWS_SECRET_ACCESS_KEY".to_owned(), "env-secret".to_owned());
        vars.insert("AWS_SESSION_TOKEN".to_owned(), "  tok-123 \n".to_owned());

        let from_env =
            resolve_default_chain_with_env("us-east-1", None, &|k| vars.get(k).cloned()).unwrap();
        assert_eq!(from_env.access_key_id, "AKIAENV");
        assert_eq!(from_env.session_token.unwrap().expose(), "tok-123");

        vars.insert("AWS_SESSION_TOKEN".to_owned(), "   ".to_owned());
        let without_token =
            resolve_default_chain_with_env("us-east-1", None, &|k| vars.get(k).cloned()).unwrap();
        assert!(without_token.session_token.is_none());
    }

    #[test]
    fn bedrock_bearer_yields_to_caller_authorization_while_sigv4_stays_authoritative() {
        let bearer = bedrock_auth(
            Some(Secret::new("bedrock-token")),
            AwsCredentialSource::DefaultChain {
                region: "us-east-1".into(),
                profile: None,
            },
            "us-east-1".into(),
            "bedrock",
            AwsAuthMode::Bearer,
        );
        let mut bearer_req = HttpRequest::new(
            "POST",
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/x/converse-stream",
        );
        bearer_req.set_header("Authorization", "Bearer caller-token");
        bearer.apply_custom(&mut bearer_req, None).unwrap();
        assert_eq!(
            bearer_req.headers.get("authorization").map(String::as_str),
            Some("Bearer caller-token")
        );

        let creds = AwsCredentials::new(
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        )
        .session_token("real-tok");
        let sigv4 = bedrock_auth(
            None,
            AwsCredentialSource::Static(creds),
            "us-east-1".into(),
            "bedrock",
            AwsAuthMode::SigV4,
        );
        let mut signed_req = HttpRequest::new(
            "POST",
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/x/converse-stream",
        );
        signed_req.set_header("Authorization", "Bearer stale");
        signed_req.set_header("X-Amz-Date", "20200101T000000Z");
        signed_req.set_header("X-Amz-Security-Token", "stale-tok");
        signed_req.set_header("Content-Type", "application/json; charset=utf-8");
        signed_req.set_header("X-Custom", "1");
        signed_req.body = Some(bytes::Bytes::from_static(b"{}"));
        sigv4.apply_custom(&mut signed_req, None).unwrap();
        let auth = signed_req.headers.get("authorization").unwrap();
        assert!(auth.starts_with("AWS4-HMAC-SHA256 "));
        assert!(auth.contains("x-custom"));
        assert_ne!(
            signed_req.headers.get("x-amz-date").map(String::as_str),
            Some("20200101T000000Z")
        );
        assert_eq!(
            signed_req
                .headers
                .get("x-amz-security-token")
                .map(String::as_str),
            Some("real-tok")
        );
        assert_eq!(
            signed_req.headers.get("content-type").map(String::as_str),
            Some("application/json; charset=utf-8")
        );
    }

    #[test]
    fn explicit_empty_bearer_token_does_not_fall_back_to_env_or_configured() {
        let fake_env = |name: &str| match name {
            "AWS_BEARER_TOKEN_BEDROCK" => Some("env-token".to_owned()),
            _ => None,
        };
        let empty = Secret::new("");
        let blank = Secret::new("   ");
        let configured = Secret::new("configured-token");

        assert_eq!(
            resolve_bearer_token_with_env(None, None, AwsAuthMode::Auto, &fake_env)
                .as_ref()
                .map(Secret::expose),
            Some("env-token")
        );
        assert_eq!(
            resolve_bearer_token_with_env(Some(&empty), None, AwsAuthMode::Auto, &fake_env)
                .as_ref()
                .map(Secret::expose),
            Some("")
        );
        assert_eq!(
            resolve_bearer_token_with_env(
                Some(&configured),
                Some(&empty),
                AwsAuthMode::Auto,
                &fake_env
            )
            .as_ref()
            .map(Secret::expose),
            Some("")
        );
        assert_eq!(
            resolve_bearer_token_with_env(
                Some(&configured),
                Some(&blank),
                AwsAuthMode::Auto,
                &fake_env
            )
            .as_ref()
            .map(Secret::expose),
            Some("   ")
        );
        assert!(
            resolve_bearer_token_with_env(None, None, AwsAuthMode::Auto, &|_| Some(String::new()))
                .is_none()
        );
    }
}
