//! TypeSafeAI System One decision provider (`typesafe_ai::provider()`).
//!
//! Port of `packages/ai/src/providers/typesafe-ai.ts`.

use crate::protocols::system_one;
use crate::provider::{AuthSource, Provider};

pub const DEFAULT_BASE_URL: &str = "https://api.typesafe.ai/v1";

/// Build the TypeSafeAI provider reading `TYPESAFE_API_KEY` lazily on each request.
pub fn provider() -> Provider {
    Provider::builder("typesafe-ai")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["TYPESAFE_API_KEY"]))
        .metadata_key("typesafe")
        .api(system_one::api().with(|o| {
            o.headers
                .insert("typesafe-danger-zone-images".into(), "true".into());
        }))
        .build()
        .expect("typesafe-ai provider definition is valid")
}
