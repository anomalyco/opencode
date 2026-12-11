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
    if let Some(url) = base_url {
        return Some(url.to_owned());
    }
    let account = account_id.filter(|s| !s.is_empty())?;
    Some(format!(
        "https://api.cloudflare.com/client/v4/accounts/{}/ai/v1",
        encode_path_segment(account)
    ))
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
