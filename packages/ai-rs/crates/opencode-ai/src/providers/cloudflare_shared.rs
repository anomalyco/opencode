//! Shared helpers for Cloudflare AI Gateway and Cloudflare Workers AI.
//!
//! Port of `packages/ai/src/providers/cloudflare-shared.ts`.

use crate::schema::options::Compatibility;

/// Environment variables Cloudflare AI Gateway reads its token from.
pub const GATEWAY_AUTH_ENV_VARS: &[&str] = &["CLOUDFLARE_API_TOKEN", "CF_AIG_TOKEN"];

/// Environment variables Cloudflare Workers AI reads its key from.
pub const WORKERS_AI_AUTH_ENV_VARS: &[&str] = &[
    "CLOUDFLARE_API_KEY",
    "CLOUDFLARE_WORKERS_AI_TOKEN",
    "CLOUDFLARE_API_TOKEN",
];

/// Percent-encode a single URL path segment (matching JS `encodeURIComponent`).
pub fn encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        let safe = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if safe {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Derive the OpenAI-compatible `/ai/v1` base URL from `base_url` or `account_id`.
pub fn ai_v1_base_url(account_id: Option<&str>, base_url: Option<&str>) -> Option<String> {
    if let Some(url) = base_url.filter(|s| !s.is_empty()) {
        return Some(url.to_owned());
    }
    let account = account_id.filter(|s| !s.is_empty())?;
    Some(format!(
        "https://api.cloudflare.com/client/v4/accounts/{}/ai/v1",
        encode_path_segment(account)
    ))
}

/// Derive the Cloudflare Run API (`/ai/run`) base URL from `account_id` or a `/ai/v1` `base_url`.
#[cfg(any(feature = "image", feature = "decision"))]
pub fn run_base_url(
    account_id: Option<&str>,
    base_url: Option<&str>,
    name: &str,
) -> std::result::Result<String, String> {
    let ai_v1 = match (base_url.filter(|s| !s.is_empty()), account_id) {
        (Some(url), _) => url.trim_end_matches('/').to_owned(),
        (None, Some(account)) if !account.trim().is_empty() => format!(
            "https://api.cloudflare.com/client/v4/accounts/{}/ai/v1",
            encode_path_segment(account)
        ),
        (None, _) => {
            return Err(format!(
                "{name}.configure requires accountId unless baseURL is supplied"
            ));
        }
    };
    let Some(prefix) = ai_v1.strip_suffix("/ai/v1") else {
        return Err(format!(
            "{name} needs accountId or a baseURL ending in /ai/v1 to derive the Run API base"
        ));
    };
    Ok(format!("{prefix}/ai/run"))
}

/// Workers AI rejects `content: null` on replayed tool-call-only assistant messages.
pub fn workers_ai_compatibility() -> Compatibility {
    Compatibility {
        require_assistant_content: Some(true),
        ..Compatibility::default()
    }
}

/// AI Gateway routes Workers AI models under `workers-ai/`.
pub fn gateway_compatibility(model_id: &str) -> Compatibility {
    if model_id.starts_with("workers-ai/") {
        workers_ai_compatibility()
    } else {
        Compatibility::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_base_url_falls_back_to_account_id() {
        assert_eq!(
            ai_v1_base_url(Some("acct-1"), Some("")).as_deref(),
            Some("https://api.cloudflare.com/client/v4/accounts/acct-1/ai/v1")
        );
        assert_eq!(ai_v1_base_url(None, Some("")), None);
        #[cfg(any(feature = "image", feature = "decision"))]
        assert_eq!(
            run_base_url(Some("acct-1"), Some(""), "cloudflare").as_deref(),
            Ok("https://api.cloudflare.com/client/v4/accounts/acct-1/ai/run")
        );
    }
}
