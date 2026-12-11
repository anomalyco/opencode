//! xAI inference provider (`xai::provider()`).
//!
//! Serves xAI Responses (`"responses"`, stateless with encrypted reasoning) as default and
//! OpenAI-compatible Chat Completions (`"chat-completions"`, sending `x-grok-conv-id` for
//! request affinity) via `provider.model_with(id, ModelDefinition::api("chat-completions"))`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::LazyLock;

use crate::protocols::{open_responses, openai_chat, xai_responses};
use crate::provider::{AuthSource, Provider};
use crate::schema::request::Request;

pub const DEFAULT_BASE_URL: &str = "https://api.x.ai/v1";

/// Build the xAI provider reading `XAI_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let responses_api = xai_responses::api().with(|o| {
        o.native_defaults = open_responses::stateless_responses();
    });
    let chat_api = openai_chat::api().with(|o| {
        o.request_headers = Some(Arc::new(|request: &Request| {
            let mut map = BTreeMap::new();
            if let Some(affinity) = &request.affinity {
                map.insert("x-grok-conv-id".into(), affinity.clone());
            }
            map
        }));
    });
    Provider::builder("xai")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["XAI_API_KEY"]))
        .api(responses_api)
        .api(chat_api)
        .build()
        .expect("xai provider definition is valid")
});

pub fn provider() -> Provider {
    PROVIDER.clone()
}
