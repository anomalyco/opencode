//! OpenCode Zen / Go inference provider (`opencode::provider()`).

use crate::protocols::{anthropic_messages, openai_chat};
use crate::provider::{AuthSource, Provider};

pub const DEFAULT_CHAT_BASE_URL: &str = "https://opencode.ai/inference/openai/v1";
pub const DEFAULT_MESSAGES_BASE_URL: &str = "https://opencode.ai/inference/anthropic/v1";

/// Build the OpenCode provider reading `OPENCODE_API_KEY` lazily on each request.
///
/// Parallel PRs register additional OpenCode APIs (`responses`, `generate-content`,
/// `interactions`) onto this provider.
pub fn provider() -> Provider {
    Provider::builder("opencode")
        .auth(AuthSource::bearer_env(["OPENCODE_API_KEY"]))
        .api(openai_chat::api().with(|o| {
            o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
        }))
        .api(anthropic_messages::api().with(|o| {
            o.base_url = Some(DEFAULT_MESSAGES_BASE_URL.to_owned());
            o.auth = Some(AuthSource::header_env("x-api-key", ["OPENCODE_API_KEY"]));
            o.metadata_key = Some("anthropic".to_owned());
        }))
        .build()
        .expect("opencode provider definition is valid")
}
