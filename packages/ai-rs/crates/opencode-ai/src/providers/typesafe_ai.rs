//! TypeSafeAI System One decision provider ([`TypeSafeAi`]).
//!
//! Port of `packages/ai/src/providers/typesafe-ai.ts`.

use crate::protocols::system_one;
use crate::provider::{AuthSource, Provider};

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.typesafe.ai/v1";

define_provider_handle! {
    /// Typed TypeSafeAI provider handle serving System One decisions.
    pub struct TypeSafeAi;
}
impl_provider_default_from_env!(TypeSafeAi);
impl_provider_decision!(TypeSafeAi);

impl TypeSafeAi {
    /// Build the TypeSafeAI provider reading `TYPESAFE_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        let pb = Provider::builder("typesafe-ai")
            .base_url(DEFAULT_BASE_URL)
            .auth(AuthSource::bearer_env(["TYPESAFE_API_KEY"]))
            .metadata_key("typesafe")
            .api(system_one::api().with(|o| {
                o.headers
                    .insert("typesafe-danger-zone-images".into(), "true".into());
            }));
        #[cfg(feature = "catalog")]
        let pb = pb.catalog(crate::catalog::typesafe_ai().clone());
        Self::from_provider(pb.build_builtin())
    }
}
