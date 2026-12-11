//! OpenCode Zen / Go inference provider (`opencode::provider()`).

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};

pub const DEFAULT_CHAT_BASE_URL: &str = "https://opencode.ai/inference/openai/v1";

/// Build the OpenCode provider reading `OPENCODE_API_KEY` lazily on each request.
///
/// Parallel PRs register additional OpenCode APIs (`responses`, `messages`, `generate-content`,
/// `interactions`) onto this provider.
pub fn provider() -> Provider {
    Provider::builder("opencode")
        .auth(AuthSource::bearer_env(["OPENCODE_API_KEY"]))
        .api(openai_chat::api().with(|o| {
            o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
        }))
        .build()
        .expect("opencode provider definition is valid")
}
