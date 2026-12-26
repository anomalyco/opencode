use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub(crate) const REDACTED: &str = "<redacted>";

pub(crate) fn is_sensitive_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "x-api-key"
            | "x-goog-api-key"
            | "api-key"
            | "xi-api-key"
            | "cf-aig-authorization"
            | "x-amz-security-token"
            | "x-auth-token"
            | "x-access-token"
    ) || lower.ends_with("-api-key")
        || lower.ends_with("-authorization")
}

pub(crate) fn is_sensitive_query_param(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "key"
            | "api_key"
            | "api-key"
            | "apikey"
            | "x-goog-api-key"
            | "x-api-key"
            | "xi-api-key"
            | "token"
            | "access_token"
            | "access-token"
            | "refresh_token"
            | "refresh-token"
            | "auth"
            | "auth_token"
            | "auth-token"
            | "secret"
            | "client_secret"
            | "client-secret"
            | "signature"
            | "sig"
            | "x-amz-signature"
            | "x-amz-security-token"
            | "x-amz-credential"
    ) || lower.ends_with("_api_key")
        || lower.ends_with("-api-key")
}

pub(crate) fn redact_url(raw: &str) -> Cow<'_, str> {
    let (before_frag, frag) = match raw.find('#') {
        Some(idx) => (&raw[..idx], &raw[idx..]),
        None => (raw, ""),
    };
    let (base, query) = match before_frag.find('?') {
        Some(idx) => (&before_frag[..idx], Some(&before_frag[idx + 1..])),
        None => (before_frag, None),
    };

    let redacted_base: Cow<'_, str> = match base.find("://") {
        Some(scheme_end) => {
            let after_scheme = scheme_end + 3;
            let auth_end = base[after_scheme..]
                .find('/')
                .map_or(base.len(), |offset| after_scheme + offset);
            let authority = &base[after_scheme..auth_end];
            match authority.rfind('@') {
                Some(at) => {
                    let mut out = String::with_capacity(base.len());
                    out.push_str(&base[..after_scheme]);
                    out.push_str(REDACTED);
                    out.push_str(&authority[at..]);
                    out.push_str(&base[auth_end..]);
                    Cow::Owned(out)
                }
                None => Cow::Borrowed(base),
            }
        }
        None => Cow::Borrowed(base),
    };

    let needs_query_redaction = query.is_some_and(|q| {
        q.split('&')
            .filter_map(|pair| pair.split_once('='))
            .any(|(key, _)| is_sensitive_query_param(key))
    });

    if matches!(redacted_base, Cow::Borrowed(_)) && !needs_query_redaction {
        return Cow::Borrowed(raw);
    }

    let mut out = String::with_capacity(raw.len());
    out.push_str(&redacted_base);
    if let Some(q) = query {
        out.push('?');
        for (idx, pair) in q.split('&').enumerate() {
            if idx > 0 {
                out.push('&');
            }
            match pair.split_once('=') {
                Some((key, _)) if is_sensitive_query_param(key) => {
                    out.push_str(key);
                    out.push('=');
                    out.push_str(REDACTED);
                }
                _ => out.push_str(pair),
            }
        }
    }
    out.push_str(frag);
    Cow::Owned(out)
}

pub(crate) struct RedactedHeaders<'a>(pub &'a BTreeMap<String, String>);

impl fmt::Debug for RedactedHeaders<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.0.iter().map(|(k, v)| {
                let value = if is_sensitive_header(k) {
                    REDACTED
                } else {
                    v.as_str()
                };
                (k, value)
            }))
            .finish()
    }
}

pub(crate) struct RedactedQuery<'a>(pub &'a BTreeMap<String, String>);

impl fmt::Debug for RedactedQuery<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.0.iter().map(|(k, v)| {
                let value = if is_sensitive_query_param(k) {
                    REDACTED
                } else {
                    v.as_str()
                };
                (k, value)
            }))
            .finish()
    }
}

#[cfg(feature = "openai")]
pub(crate) struct RedactedHeaderPairs<'a>(pub &'a [(String, String)]);

#[cfg(feature = "openai")]
impl fmt::Debug for RedactedHeaderPairs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(k, v)| {
                let value = if is_sensitive_header(k) {
                    REDACTED
                } else {
                    v.as_str()
                };
                (k, value)
            }))
            .finish()
    }
}

#[cfg(feature = "openai")]
pub(crate) struct RedactedQueryPairs<'a>(pub &'a [(String, String)]);

#[cfg(feature = "openai")]
impl fmt::Debug for RedactedQueryPairs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(k, v)| {
                let value = if is_sensitive_query_param(k) {
                    REDACTED
                } else {
                    v.as_str()
                };
                (k, value)
            }))
            .finish()
    }
}

pub(crate) struct RedactedUrl<'a>(pub &'a str);

impl fmt::Debug for RedactedUrl<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&redact_url(self.0), f)
    }
}

pub(crate) struct RedactedOptUrl<'a>(pub Option<&'a str>);

impl fmt::Debug for RedactedOptUrl<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(url) => f.debug_tuple("Some").field(&RedactedUrl(url)).finish(),
            None => f.write_str("None"),
        }
    }
}

/// A credential value that never prints or serializes itself.
///
/// `Debug`, `Display`, and `Serialize` all produce `"<redacted>"`.
/// Call [`Secret::expose`] to read the underlying value.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Arc<str>);

impl Secret {
    /// Wrap a credential string in a redacting `Secret`.
    pub fn new(value: impl Into<String>) -> Self {
        Self(Arc::from(value.into()))
    }

    /// Read the underlying credential value.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Returns `true` when the secret holds only the `"<redacted>"` placeholder.
    pub fn is_placeholder(&self) -> bool {
        self.0.as_ref() == REDACTED
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(REDACTED)
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_prints_or_serializes_raw_value() {
        let secret = Secret::new("sk-live-super-secret-value");
        assert_eq!(format!("{secret}"), "<redacted>");
        assert_eq!(format!("{secret:?}"), "<redacted>");
        assert_eq!(serde_json::to_string(&secret).unwrap(), "\"<redacted>\"");
        assert_eq!(secret.expose(), "sk-live-super-secret-value");
        assert!(!secret.is_placeholder());
        assert!(Secret::new("<redacted>").is_placeholder());
    }

    #[test]
    fn placeholder_secret_is_rejected() {
        let auth = crate::provider::AuthSource::bearer("<redacted>");
        assert!(auth.resolve("openai", None).is_err());
    }

    #[cfg(feature = "openai")]
    #[test]
    fn empty_api_key_preserves_env_auth_source() {
        let model = crate::providers::OpenAi::from_env()
            .api_key("")
            .model("gpt-5.4");
        assert!(matches!(
            model.auth(),
            crate::provider::AuthSource::Env { .. }
        ));
        let whitespace = crate::providers::OpenAi::from_env()
            .api_key("   ")
            .model("gpt-5.4");
        assert!(whitespace.auth().resolve("openai", None).is_err());
    }
}
